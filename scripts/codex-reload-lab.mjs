// Private peer for the Rust integration test. Never accepts an external endpoint.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { once } from "node:events";
import {
  existsSync,
  mkdirSync,
  readFileSync,
  realpathSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { basename, dirname, isAbsolute, join } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";
import { zstdDecompressSync } from "node:zlib";

const [target, control] = process.argv.slice(2);
const root = realpathSync(process.cwd());
assert.equal(dirname(root), realpathSync(tmpdir()));
assert.match(basename(root), /^mf-p54-[a-f0-9-]{36}$/);
for (const id of [target, control]) {
  assert.match(id, /^[a-f0-9-]{36}$/);
}
const cli = process.env.MF_P54_CLI;
assert.ok(
  cli && isAbsolute(cli),
  "Set MF_P54_CLI to the installed Codex executable"
);
const env = {};
for (const key of [
  "PATH",
  "SystemRoot",
  "COMSPEC",
  "WINDIR",
  "PATHEXT",
  "PROCESSOR_ARCHITECTURE",
  "NUMBER_OF_PROCESSORS",
]) {
  if (process.env[key]) {
    env[key] = process.env[key];
  }
}
for (const key of [
  "HOME",
  "USERPROFILE",
  "LOCALAPPDATA",
  "APPDATA",
  "CODEX_HOME",
  "CODEX_SQLITE_HOME",
  "XDG_CONFIG_HOME",
  "TMP",
  "TEMP",
]) {
  env[key] = root;
}
env.HTTP_PROXY = env.HTTPS_PROXY = "http://127.0.0.1:1";
env.NO_PROXY = "127.0.0.1";
let capture = Promise.withResolvers();
const route = randomBytes(24).toString("hex");
const local = createServer(async (req, res) => {
  if (req.method !== "POST" || req.url !== `/${route}/responses`) {
    res.writeHead(404).end();
    return;
  }
  const chunks = [];
  for await (const chunk of req) {
    chunks.push(chunk);
  }
  const raw = Buffer.concat(chunks);
  const bytes =
    req.headers["content-encoding"] === "zstd" ? zstdDecompressSync(raw) : raw;
  capture.resolve({ body: JSON.parse(bytes), res });
});
local.listen(0, "127.0.0.1");
await once(local, "listening");
local.unref();
const endpoint = `http://127.0.0.1:${local.address().port}/${route}`;
const provider = `model_provider="mf_lab"
model="gpt-5.1-codex"
approval_policy="never"
sandbox_mode="read-only"
thread_unload_delay_secs=1
check_for_update_on_startup=false
openai_base_url="${endpoint}"
[analytics]
enabled=false
[model_providers.mf_lab]
name="Isolated test sink"
wire_api="responses"
base_url="${endpoint}"
request_max_retries=0
stream_max_retries=0
`;
writeFileSync(join(root, "config.toml"), provider, { flag: "wx" });
const MISSING_CLOSE = /missing close/;
const CHANGED_DURING_RELEASE = /changed during release/;
const DISCONNECTED = /disconnected/;
const WRONG_HOST = /wrong host/;
const sockets = [];
const hosts = [];
const pipe = createInterface({ input: process.stdin });
const replies = pipe[Symbol.asyncIterator]();
function stop() {
  for (const { child } of hosts) {
    if (child.exitCode === null) {
      child.kill();
    }
  }
}
process.once("exit", stop);
pipe.once("close", stop);
const measureDefault = process.env.MF_NATURAL_RELEASE === "1";
const watchdog = setTimeout(
  () => {
    stop();
    process.exit(1);
  },
  measureDefault ? 160_000 : 60_000
);

const addressPattern = /listening on: (ws:\/\/127\.0\.0\.1:\d+)\s*$/;
function startHost(home) {
  const hostEnv = { ...env };
  for (const key of Object.keys(hostEnv)) {
    if (hostEnv[key] === root) {
      hostEnv[key] = home;
    }
  }
  const token = randomBytes(32).toString("hex");
  const secret = join(home, `token-${hosts.length}`);
  writeFileSync(secret, token, { mode: 0o600, flag: "wx" });
  const child = spawn(
    cli,
    [
      "app-server",
      "--listen",
      "ws://127.0.0.1:0",
      "--ws-auth",
      "capability-token",
      "--ws-token-file",
      secret,
    ],
    { env: hostEnv, cwd: home, windowsHide: true }
  );
  const address = new Promise((resolve, reject) => {
    for (const stream of [child.stdout, child.stderr]) {
      createInterface({ input: stream }).on("line", (line) => {
        const match = line.match(addressPattern);
        if (match) {
          resolve(match[1]);
        }
      });
    }
    child.once("exit", () =>
      reject(new Error("Isolated host stopped before binding"))
    );
  });

  const host = {
    child,
    token,
    address,
    closed: [],
    secret,
    exit: once(child, "exit"),
  };
  hosts.push(host);
  return host;
}
const original = startHost(root);
const closed = original.closed;
async function connect(name, host = original) {
  const { address, token, closed: notifications } = host;
  const ws = new WebSocket(await address, {
    headers: { Authorization: `Bearer ${token}` },
  });
  sockets.push(ws);
  await once(ws, "open");
  let serial = 0;
  const pending = new Map();
  ws.onmessage = ({ data }) => {
    const msg = JSON.parse(data);
    if (msg.method === "thread/closed") {
      notifications.push(msg.params.threadId);
    }
    const finish = pending.get(msg.id);
    if (finish) {
      finish(msg);
    }
  };
  const send = (request) => ws.send(JSON.stringify(request));
  const call = (method, params = {}) =>
    new Promise((resolve, reject) => {
      const id = ++serial;
      const timer = setTimeout(
        () => reject(new Error(`Timed out: ${method}`)),
        10_000
      );
      pending.set(id, (msg) => {
        clearTimeout(timer);
        pending.delete(id);
        if (msg.error) {
          reject(new Error(`${method}: ${msg.error.message}`));
        } else {
          resolve(msg.result);
        }
      });
      send({ id, method, params });
    });
  await call("initialize", { clientInfo: { name, version: "0.1" } });
  send({ method: "initialized", params: {} });
  return Object.assign(call, { host, ws });
}

async function loaded(call) {
  const ids = new Set();
  let cursor;
  do {
    const page = await call("thread/loaded/list", { cursor, limit: 1 });
    for (const id of page.data) {
      ids.add(id);
    }
    cursor = page.nextCursor;
    assert.ok(ids.size <= 3);
  } while (cursor);
  return ids;
}
const digest = () =>
  createHash("sha256")
    .update(
      readFileSync(
        join(
          root,
          "sessions/2026/01/01",
          `rollout-2026-01-01T00-00-00-${target}.jsonl`
        )
      )
    )
    .digest("hex");
function checkTurn(result, id, expected) {
  assert.equal(result.thread.id, id);
  const inputs = result.thread.turns
    .flatMap((turn) => turn.items)
    .filter((item) => item.type === "userMessage");
  assert.deepEqual(
    inputs.flatMap((item) => item.content.map((part) => part.text)),
    [expected]
  );
}
async function idle(call, id) {
  const { thread } = await call("thread/read", { threadId: id });
  assert.equal(thread.id, id);
  assert.equal(thread.status.type, "idle");
}
// Stop at request capture. Never return tokens or a tool call.
async function verifyContext(call, old, changed, compacted = false) {
  capture = Promise.withResolvers();
  const text = "MF54_CHECK_CONTEXT";
  await call("turn/start", {
    threadId: target,
    input: [{ type: "text", text, text_elements: [] }],
  });
  const { body, res } = await Promise.race([
    capture.promise,
    delay(12_000, null, { ref: false }).then(() => {
      throw new Error("No local model request received");
    }),
  ]);
  const messages = body.input
    .filter((item) => item.role === "user")
    .flatMap((item) => item.content.map((part) => part.text));
  if (compacted) {
    assert.ok(
      JSON.stringify(body.input).includes("MF6_STALE_SUMMARY"),
      "replacement summary was not replayed"
    );
    assert.ok(
      !messages.includes(changed),
      "compacted history did not replace earlier input"
    );
  } else {
    assert.ok(messages.includes(changed), "edited message missing");
  }
  if (process.env.MF_TURN_CHECK === "1") {
    if (compacted) {
      assert.ok(JSON.stringify(body.input).includes("MF_REMOVE_MIDDLE"));
      console.error("Deleted middle turn survived in replacement history");
    } else {
      assert.ok(messages.includes("MF_KEEP_FIRST"));
    }
  }
  assert.ok(messages.includes(text), "current message missing");
  assert.ok(!JSON.stringify(body.input).includes(old), "old marker in input");
  assert.ok(
    !JSON.stringify(body.input).includes("MF54_CONTROL"),
    "control mixed into target"
  );
  const state = await call("thread/read", { threadId: target });
  assert.equal(state.thread.status.type, "active");
  await assert.rejects(idle(call, target), { name: "AssertionError" });
  if (!compacted) {
    await idle(call, control);
  }
  console.error(
    compacted
      ? "Compacted replay used stale summary instead of edited history"
      : "Local request contained edited history only; active turn refused by idle check"
  );
  if (compacted) {
    // Drop the sole client of the second isolated server while the synthetic
    // model request is pending. Never exercise this on an existing desktop.
    const disconnected = once(call.ws, "close");
    call.ws.close();
    await disconnected;
    await delay(2500);
    const observer = await connect("memory_forge_observer", call.host);
    const retained = (await loaded(observer)).has(target);
    const status = retained
      ? (await observer("thread/read", { threadId: target })).thread.status.type
      : "unloaded";
    console.error(
      `After sole client disconnect: status=${status}, requestOpen=${!res.destroyed}`
    );
    if (res.destroyed) {
      return;
    }
  }
  res
    .writeHead(400, { "content-type": "application/json" })
    .end(JSON.stringify({ error: { message: "Synthetic request complete" } }));
}
// Same ID and edited rollout on a different host, with a replacement
// history that was produced before the edit. This is not Zstd storage.
async function compactedHost() {
  const home = join(root, "second");
  const folder = "sessions/2026/01/01";
  const name = `rollout-2026-01-01T00-00-00-${target}.jsonl`;
  mkdirSync(join(home, folder), { recursive: true });
  writeFileSync(join(home, "config.toml"), provider, { flag: "wx" });
  const rollout = readFileSync(join(root, folder, name), "utf8");
  const summary = process.env.MF_TURN_CHECK === "1"
    ? "MF6_STALE_SUMMARY MF_REMOVE_MIDDLE"
    : "MF6_STALE_SUMMARY";
  const compacted = {
    timestamp: "2026-01-01T00:00:15.000Z",
    type: "compacted",
    payload: {
      message: summary,
      replacement_history: [
        {
          type: "message",
          role: "user",
          content: [{ type: "input_text", text: summary }],
        },
      ],
    },
  };
  writeFileSync(
    join(home, folder, name),
    `${rollout}${JSON.stringify(compacted)}\n`,
    { flag: "wx" }
  );
  const other = startHost(home);
  const client = await connect("memory_forge_compacted", other);
  assert.equal((await loaded(client)).size, 0);
  return client;
}
// Keep an unrelated turn in flight on the same socket throughout the actual
// Rust edit. Its model endpoint is the isolated local test sink above.
async function activeControl(call) {
  const { thread } = await call("thread/start", {
    modelProvider: "mf_lab",
    ephemeral: true,
  });
  const threadId = thread.id;
  assert.ok(threadId !== target && threadId !== control);
  capture = Promise.withResolvers();
  const { turn } = await call("turn/start", {
    threadId,
    input: [{ type: "text", text: "MF84_ACTIVE_CONTROL", text_elements: [] }],
  });
  const { res, body } = await Promise.race([
    capture.promise,
    delay(10_000, null, { ref: false }).then(() => {
      throw new Error("Missing active control request");
    }),
  ]);
  assert.ok(JSON.stringify(body.input).includes("MF84_ACTIVE_CONTROL"));
  async function verify() {
    const state = await call("thread/read", { threadId });
    assert.equal(state.thread.status.type, "active");
    assert.ok(!(res.destroyed || res.writableEnded));
    assert.ok(!closed.includes(threadId));
  }
  await verify();
  return {
    threadId,
    verify,
    async finish() {
      await verify();
      await call("turn/interrupt", { threadId, turnId: turn.id });
      await call("thread/unsubscribe", { threadId });
      const deadline = Date.now() + 10_000;
      while ((await loaded(call)).has(threadId) && Date.now() < deadline) {
        await delay(100);
      }
      assert.deepEqual(await loaded(call), new Set([target, control]));
      console.error("Active control survived target unload, edit and resume");
    },
  };
}

// Only observations from our original host and this release attempt count.
function requireReleased(owner, events, remaining, expected, current, active) {
  assert.equal(owner.host, original, "wrong host");
  assert.equal(owner.ws.readyState, WebSocket.OPEN, "disconnected");
  assert.ok(events.includes(target), "missing close");
  assert.ok(!events.includes(control), "control closed");
  assert.deepEqual(
    remaining,
    new Set(active ? [control, active.threadId] : [control])
  );
  assert.equal(expected, current, "changed during release");
}
// Synthetic threads only. A remains subscribed while B requests the move.
// The Rust editor must only run after the original file has returned.
async function archiveRoundTrip(observer, params, hash, active) {
  const start = closed.length;
  const name = `rollout-2026-01-01T00-00-00-${target}.jsonl`;
  const live = join(root, "sessions", "2026", "01", "01", name);
  const moved = join(root, "archived_sessions", name);
  assert.equal(observer.host, original);
  assert.ok((await loaded(observer)).has(target));
  await observer("thread/archive", params);
  assert.ok(!existsSync(live));
  assert.equal(
    createHash("sha256").update(readFileSync(moved)).digest("hex"),
    hash
  );
  const archived = await loaded(observer);
  console.error("Archive: target loaded =", archived.has(target));
  assert.deepEqual(archived, new Set([control, active.threadId]));
  await active.verify();
  const restored = await observer("thread/unarchive", params);
  assert.equal(restored.thread.id, target);
  assert.ok(!existsSync(moved));
  assert.equal(digest(), hash);
  const remaining = await loaded(observer);
  console.error(
    "Unarchive: same ID and bytes, target loaded =",
    remaining.has(target),
    "close observed =",
    closed.slice(start).includes(target)
  );
  assert.deepEqual(remaining, archived);
  await active.verify();
  return remaining;
}

async function lifecycle() {
  const a = await connect("memory_forge_a");
  let b = await connect("memory_forge_b");
  const params = { threadId: target };
  const resume = { ...params, modelProvider: "mf_lab" };
  const old = "MF54_OLD";
  const changed = "MF54_NEW_变长验证";
  checkTurn(await a("thread/resume", resume), target, old);
  checkTurn(
    await a("thread/resume", { threadId: control }),
    control,
    "MF54_CONTROL"
  );
  assert.deepEqual(await loaded(b), new Set([target, control]));
  assert.equal((await b("thread/unsubscribe", params)).status, "notSubscribed");
  checkTurn(
    await b("thread/read", { ...params, includeTurns: true }),
    target,
    old
  );
  assert.equal((await b("thread/unsubscribe", params)).status, "notSubscribed");
  await delay(2000);
  assert.deepEqual(await loaded(b), new Set([target, control]));
  assert.equal(closed.length, 0);
  console.error("Read-only observer cannot unsubscribe the original owner");
  // A successful unsubscribe is not a release receipt. Rejoining before
  // the grace period expires must keep the target loaded.
  const checkpoint = closed.length;
  const originalDigest = digest();
  assert.equal((await a("thread/unsubscribe", params)).status, "unsubscribed");
  checkTurn(await a("thread/resume", resume), target, old);
  await delay(2000);
  assert.deepEqual(await loaded(b), new Set([target, control]));
  assert.equal(closed.length, checkpoint);
  assert.equal(digest(), originalDigest);
  console.error("Rejoining during grace cancelled target unload");
  checkTurn(await b("thread/resume", resume), target, old);
  await idle(a, target);
  assert.equal((await a("thread/unsubscribe", params)).status, "unsubscribed");
  await delay(2500);
  assert.deepEqual(await loaded(a), new Set([target, control]));
  assert.equal(closed.length, 0);
  console.error("Both threads still loaded while B holds target");
  // Only the isolated subscriber drops its transport. The observer retains
  // the control thread and must see the target disappear on the SAME host.
  const beforeDisconnect = digest();
  const disconnected = once(b.ws, "close");
  b.ws.close();
  await disconnected;
  assert.equal(b.ws.readyState, WebSocket.CLOSED);
  assert.equal(sockets.pop(), b.ws);
  const deadline = Date.now() + 10_000;
  while ((await loaded(a)).has(target) && Date.now() < deadline) {
    await delay(150);
  }
  assert.deepEqual(await loaded(a), new Set([control]));
  assert.equal(digest(), beforeDisconnect);
  assert.ok(!closed.includes(control));
  console.error(
    "Last subscriber disconnected: target unloaded, control still loaded"
  );
  b = await connect("memory_forge_reconnected");
  checkTurn(await b("thread/resume", resume), target, old);
  assert.deepEqual(await loaded(a), new Set([target, control]));
  for (const [op, owner, expected] of [
    ["edit", b, changed],
    ["restore", a, old],
    ["context", a, changed],
  ]) {
    const active = op === "context" ? await activeControl(owner) : undefined;
    await idle(owner, target);
    const hash = digest();
    let remaining;
    if (active && process.env.MF_ARCHIVE_TEST === "1") {
      remaining = await archiveRoundTrip(b, params, hash, active);
    } else {
      const start = closed.length;
      assert.equal(
        (await owner("thread/unsubscribe", params)).status,
        "unsubscribed"
      );
      const until = Date.now() + 10_000;
      while (!closed.slice(start).includes(target) && Date.now() < until) {
        await delay(100);
      }
      remaining = await loaded(owner);
      const events = closed.slice(start);
      requireReleased(owner, events, remaining, hash, digest(), active);
      await active?.verify();
      assert.throws(
        () => requireReleased(owner, [], remaining, hash, hash),
        MISSING_CLOSE
      );
      assert.throws(
        () =>
          requireReleased(owner, events, remaining, hash, "different", active),
        CHANGED_DURING_RELEASE
      );
      assert.throws(() =>
        requireReleased(owner, events, new Set([control, target]), hash, hash)
      );
      assert.throws(
        () =>
          requireReleased(
            { host: original, ws: { readyState: WebSocket.CLOSED } },
            events,
            remaining,
            hash,
            hash
          ),
        DISCONNECTED
      );
    }
    assert.ok(sockets.every((s) => s.readyState === WebSocket.OPEN));
    process.stdout.write(`${op} ${hash}\n`);
    assert.equal((await replies.next()).value, "ok");
    await active?.verify();
    // Verify the persisted view on a separate connection before resuming.
    const observer = owner === a ? b : a;
    checkTurn(
      await observer("thread/read", { ...params, includeTurns: true }),
      target,
      expected
    );
    assert.deepEqual(await loaded(owner), remaining);
    console.error(`${op}: readback did not reload target`);
    checkTurn(await a("thread/resume", resume), target, expected);
    await active?.finish();
    checkTurn(
      await a("thread/read", { ...params, includeTurns: true }),
      target,
      expected
    );
    checkTurn(
      await a("thread/read", { threadId: control, includeTurns: true }),
      control,
      "MF54_CONTROL"
    );
    assert.deepEqual(await loaded(a), new Set([target, control]));
    assert.ok(!closed.includes(control));
    console.error(`${op} verified: target reloaded and control unchanged`);
  }
  const secondary = await compactedHost();
  assert.throws(
    () =>
      requireReleased(secondary, [target], new Set([control]), "same", "same"),
    WRONG_HOST
  );
  const view = await secondary("thread/resume", resume);
  assert.equal(view.thread.id, target);
  assert.deepEqual(await loaded(secondary), new Set([target]));
  assert.deepEqual(await loaded(a), new Set([target, control]));
  await verifyContext(secondary, old, changed, true);
  await idle(a, target);
  await verifyContext(a, old, changed);
}
// Observe a real default idle interval without changing the fast fixture.
async function naturalRelease() {
  const home = join(root, "default-delay");
  const folder = "sessions/2026/01/01";
  mkdirSync(join(home, folder), { recursive: true });
  const defaults = provider.replace("thread_unload_delay_secs=1\n", "");
  assert.ok(!defaults.includes("thread_unload_delay_secs"));
  writeFileSync(join(home, "config.toml"), defaults, { flag: "wx" });
  for (const id of [target, control]) {
    const name = `rollout-2026-01-01T00-00-00-${id}.jsonl`;
    writeFileSync(
      join(home, folder, name),
      readFileSync(join(root, folder, name)),
      { flag: "wx" }
    );
  }
  const host = startHost(home);
  const client = await connect("memory_forge_default", host);
  const observer = await connect("memory_forge_monitor", host);
  const params = { threadId: target };
  for (const threadId of [target, control]) {
    await client("thread/resume", { threadId, modelProvider: "mf_lab" });
    await idle(client, threadId);
  }
  assert.deepEqual(await loaded(observer), new Set([target, control]));
  const start = performance.now();
  assert.equal(
    (await client("thread/unsubscribe", params)).status,
    "unsubscribed"
  );
  while (!host.closed.includes(target) && performance.now() - start < 90_000) {
    await delay(250);
  }
  const elapsed = Math.round(performance.now() - start);
  assert.ok(host.closed.includes(target), "No default-delay close observed");
  assert.ok(!host.closed.includes(control));
  assert.deepEqual(await loaded(observer), new Set([control]));
  await idle(client, control);
  console.error(
    `Default delay: target closed after ${elapsed} ms; subscribed idle control remained loaded`
  );
}

try {
  if (process.argv[4] === "--compaction-study") {
    const { study } = await import("./codex-compaction-lab.mjs");
    await study({
      environment: env,
      root,
      target,
      provider,
      startHost,
      connect,
      resetCapture() {
        capture = Promise.withResolvers();
        return capture.promise;
      },
    });
  } else if (process.env.MF_TURN_CHECK === "1") {
    // Compare two isolated replays of the same shortened synthetic rollout.
    const stale = await compactedHost();
    await stale("thread/resume", { threadId: target, modelProvider: "mf_lab" });
    await verifyContext(stale, "MF_KEEP_FIRST", "MF_KEEP_LAST", true);
    const client = await connect("memory_forge_turns");
    await client("thread/resume", { threadId: control, modelProvider: "mf_lab" });
    const result = await client("thread/resume", { threadId: target, modelProvider: "mf_lab" });
    assert.deepEqual(result.thread.turns.map(t => t.id), ["test", "last"]);
    assert.ok(!JSON.stringify(result.thread.turns).includes("MF_REMOVE_MIDDLE"));
    await verifyContext(client, "MF_REMOVE_MIDDLE", "MF_KEEP_LAST");
  } else {
    await lifecycle();
  }
  if (measureDefault) {
    await naturalRelease();
  }
} finally {
  clearTimeout(watchdog);
  for (const socket of sockets) {
    socket.close();
  }
  stop();
  await Promise.all(hosts.map((host) => host.exit));
  local.close();
  local.closeAllConnections();
  pipe.close();
  for (const host of hosts) {
    unlinkSync(host.secret);
  }
}
