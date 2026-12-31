// Isolated Codex replay experiment. Accepts no rollout paths or thread IDs.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import {
  mkdirSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";

const stamp = "2026-01-01T00:00:00.000Z";
const stateDatabase = /^state_\d+\.sqlite$/;
const historyDatabase = /^thread_history_\d+\.sqlite$/;
const marker = "MF_PRIVATE_MANGO";
const paraphrase = "MF_REWORDED_FRUIT";
const base = "MF_SAFE_CHECKPOINT_56";
const old = "MF_STALE_CHECKPOINT_58";
const last = "MF_STALE_CHECKPOINT_62";
const tail = "MF_FRESH_QUESTION";
const target = "019b76da-a800-7000-8000-000000000058";
const control = "019b76da-a800-7000-8000-000000000059";
const user = (text) => ({
  type: "message",
  role: "user",
  content: [{ type: "input_text", text }],
});
const raw = (type, payload) => ({ timestamp: stamp, type, payload });
const event = (type, fields = {}) => raw("event_msg", { type, ...fields });

const selected = [58, 59, 60, 61];
const rebuilt = "MF_REBUILT_FIXTURE";
function checkpoint(summary) {
  return [
    raw("compacted", {
      message: summary,
      replacement_history: [user(summary)],
    }),
    event("context_compacted"),
  ];
}

// Model both between-turn and in-turn checkpoints. The number is a test
// annotation only; it never goes into the serialized Codex rollout.
function fixture(home, blank) {
  const rows = [];
  function put(n, ...events) {
    for (const row of events) {
      rows.push({ n, row });
    }
  }
  put(
    0,
    raw("session_meta", {
      id: target,
      timestamp: stamp,
      cwd: home,
      originator: "codex_cli_rs",
      cli_version: "0.180.0",
      source: "cli",
      model_provider: "mf_lab",
      base_instructions: { text: "synthetic" },
    })
  );
  for (let n = 1; n <= 65; n++) {
    const id = `turn-${n}`;
    const removedPrompt = blank ? "" : marker + n;
    const prompt = selected.includes(n) ? removedPrompt : `MF_USER_${n}`;
    const reply = `MF_REPLY_${n}`;
    put(
      n,
      event("task_started", { turn_id: id, started_at: 1_767_225_600 + n }),
      raw("response_item", user(prompt)),
      event("user_message", {
        message: prompt,
        images: [],
        local_images: [],
        text_elements: [],
      })
    );
    if (n === 62) {
      put(n, ...checkpoint(`${last} ${paraphrase}`));
    }
    if (n === 60 || n === 63) {
      const call_id = `mf-call-${n}`;
      put(
        n,
        raw("response_item", {
          type: "function_call",
          name: "synthetic",
          arguments: "{}",
          call_id,
        }),
        raw("response_item", {
          type: "function_call_output",
          call_id,
          output: n === 60 ? "MF_DROP_TOOL" : "MF_KEEP_TOOL",
        })
      );
    }
    put(
      n,
      raw("response_item", {
        type: "message",
        role: "assistant",
        content: [{ type: "output_text", text: reply }],
      }),
      event("agent_message", { message: reply }),
      event("task_complete", { turn_id: id, completed_at: 1_767_225_601 + n })
    );
    if (n === 56) {
      put(n, ...checkpoint(base));
    }
    if (n === 58) {
      put(n, ...checkpoint(`${old} ${marker}`));
    }
  }
  return rows;
}

// Explicitly list which checkpoints survive each synthetic transformation.
const cases = {
  original: [56, 58, 62],
  "blank-original": [56, 58, 62],
  "keep-both": [56, 58, 62],
  "message-only": [56, 58, 62],
  "remove-latest": [56, 58],
  legacy: [56, 62],
  clean: [56],
  "no-base": [],
  truncated: [56],
  "later-quote": [56],
  "hidden-old": [56, 58],
  "same-home": [56],
  opaque: [56],
  "recompact-stale": [56, 58, 62],
  "recompact-clean": [56],
};
const intact = (scenario) => ["original", "blank-original"].includes(scenario);
function retain(scenario, n, row) {
  if (row.type === "compacted" || row.payload.type === "context_compacted") {
    return cases[scenario].includes(n);
  }
  return !selected.includes(n) || intact(scenario);
}

function candidate(home, scenario) {
  const output = [];
  for (const { n, row } of fixture(home, scenario === "blank-original")) {
    if (!retain(scenario, n, row)) {
      continue;
    }
    if (n === 62 && row.type === "compacted") {
      if (scenario === "message-only") {
        row.payload.message = "edited";
      }
      if (scenario === "legacy") {
        row.payload.replacement_history = undefined;
      }
    }
    if (
      scenario === "later-quote" &&
      n === 63 &&
      row.payload.type === "function_call_output"
    ) {
      row.payload.output += ` ${marker}`;
    }
    output.push(JSON.stringify(row));
    if (
      scenario === "truncated" &&
      n === 8 &&
      row.payload.type === "user_message"
    ) {
      output.push(
        '{"timestamp":"2026-01-01T00:00:00.000Z","type":"response_item","payload":{"type":"reasoning","encrypted_content":"cut'
      );
    }
  }
  if (scenario === "opaque") {
    output.push(
      JSON.stringify(
        raw("compacted", {
          message: "",
          replacement_history: [
            { type: "compaction", encrypted_content: "MF_OPAQUE_PLACEHOLDER" },
          ],
        })
      )
    );
  }
  if (scenario === "hidden-old") {
    output.push(
      ...checkpoint("MF_NEW_SAFE_SUMMARY").map((row) => JSON.stringify(row))
    );
  }
  return `${output.join("\n")}\n`;
}

async function request(call, resetCapture, compact) {
  const pending = resetCapture();
  if (compact) {
    await call("thread/compact/start", { threadId: target });
  } else {
    await call("turn/start", {
      threadId: target,
      input: [{ type: "text", text: tail, text_elements: [] }],
    });
  }
  return Promise.race([
    pending,
    delay(10_000, null, { ref: false }).then(() => {
      throw new Error("No loopback request");
    }),
  ]);
}

// A constant response isolates what Codex carries forward independently
// of any wording a real model might generate.
async function recompact(call, resetCapture, file, stale) {
  const { body, res } = await request(call, resetCapture, true);
  assert.equal(JSON.stringify(body.input).includes(paraphrase), stale);
  replyWithSummary(res);
  await waitForSummary(call, file, stale);
  return readFileSync(file, "utf8");
}

function replyWithSummary(res) {
  const message = {
    id: "msg_1",
    type: "message",
    status: "completed",
    role: "assistant",
    content: [{ type: "output_text", text: rebuilt, annotations: [] }],
  };
  const packet = [
    {
      type: "response.created",
      response: { id: "resp_1", status: "in_progress" },
    },
    {
      type: "response.output_item.added",
      output_index: 0,
      item: { ...message, content: [], status: "in_progress" },
    },
    { type: "response.output_item.done", output_index: 0, item: message },
    {
      type: "response.completed",
      response: { id: "resp_1", status: "completed", output: [message] },
    },
  ];
  res
    .writeHead(200, { "content-type": "text/event-stream" })
    .end(
      packet
        .map((e) => `event: ${e.type}\ndata: ${JSON.stringify(e)}\n\n`)
        .join("")
    );
}

async function waitForSummary(call, file, stale) {
  for (let i = 0; i < 60; i++) {
    await delay(100);
    const status = await call("thread/read", { threadId: target });
    if (status.thread.status.type !== "idle") {
      continue;
    }
    const bytes = readFileSync(file, "utf8");
    const summary = bytes
      .trim()
      .split("\n")
      .map((s) => JSON.parse(s))
      .findLast((r) => r.type === "compacted").payload;
    if (!summary.message.includes(rebuilt)) {
      continue;
    }
    assert(!summary.message.includes(paraphrase));
    assert.equal(
      JSON.stringify(summary.replacement_history).includes(paraphrase),
      stale
    );
    return bytes;
  }
  throw new Error("No persisted compaction");
}

function checkTurns(thread, original) {
  const ids = thread.turns
    .map((t) => t.id)
    .filter((id) => id.startsWith("turn-"));
  const expected = Array.from({ length: 65 }, (_, i) => i + 1).filter(
    (n) => original || !selected.includes(n)
  );
  assert.deepEqual(
    ids,
    expected.map((n) => `turn-${n}`)
  );
  return ids.length;
}

async function finish(call) {
  call.ws.close();
  call.host.child.kill();
  await call.host.exit;
}

function report(body, res, bytes, scenario, count, stale, quoted) {
  const input = JSON.stringify(body.input);
  res
    .writeHead(400, { "content-type": "application/json" })
    .end(JSON.stringify({ error: { message: "Synthetic stop" } }));
  assert(input.includes(tail));
  assert.equal(input.includes(old), scenario === "remove-latest");
  assert.equal(input.includes(paraphrase), stale, scenario);
  assert.equal(input.includes(marker), quoted, scenario);
  assert.equal(
    input.includes(rebuilt),
    scenario.startsWith("recompact-"),
    scenario
  );
  assert(!input.includes("MF_DROP_TOOL"));
  assert.equal(input.includes("MF_OPAQUE_PLACEHOLDER"), scenario === "opaque");
  if (scenario === "hidden-old") {
    assert(bytes.includes(marker));
    assert(input.includes("MF_NEW_SAFE_SUMMARY"));
  }
  if (
    ["clean", "no-base", "truncated", "same-home", "recompact-clean"].includes(
      scenario
    )
  ) {
    assert(!(bytes.includes(marker) || bytes.includes(paraphrase)));
    assert.equal(input.includes(base), scenario !== "no-base");
    for (const n of [57, 62, 63, 64, 65]) {
      assert(input.includes(`MF_USER_${n}`));
      if (scenario !== "recompact-clean") {
        assert(input.includes(`MF_REPLY_${n}`));
      }
      assert(bytes.includes(`MF_REPLY_${n}`));
    }
    assert(
      !(
        JSON.stringify(body).includes(marker) ||
        JSON.stringify(body).includes(paraphrase)
      )
    );
    if (scenario !== "recompact-clean") {
      assert(input.includes("MF_KEEP_TOOL"));
      assert.equal(
        body.input.filter((x) => x.call_id === "mf-call-63").length,
        2
      );
    }
  }
  console.log(
    scenario,
    "turn IDs",
    count,
    "input bytes",
    Buffer.byteLength(input),
    "marker in file",
    bytes.includes(marker) || bytes.includes(paraphrase),
    "marker in request",
    input.includes(marker) || input.includes(paraphrase)
  );
}
export async function study({
  environment,
  root,
  target: id,
  provider,
  startHost,
  connect,
  resetCapture,
}) {
  assert.equal(id, target);
  async function open(home, bytes, replace = false) {
    const folder = join(home, "sessions/2026/01/01");
    mkdirSync(folder, { recursive: true });
    if (!replace) {
      writeFileSync(join(home, "config.toml"), provider, { flag: "wx" });
    }
    const file = join(folder, `rollout-2026-01-01T00-00-00-${id}.jsonl`);
    writeFileSync(file, bytes, { flag: replace ? "w" : "wx" });
    const call = await connect("mf_compaction_study", startHost(home));
    const { thread } = await call("thread/resume", {
      threadId: id,
      modelProvider: "mf_lab",
    });
    return { call, file, thread };
  }
  // Drive the actual bundled helper through the isolated app-server. Its
  // provider only accepts requests on the private loopback route.
  const profile = join(root, "helper");
  mkdirSync(profile);
  writeFileSync(join(profile, "config.toml"), provider, { flag: "wx" });
  const source = fileURLToPath(
    new URL(
      "../src-tauri/crates/ssh-transport/src/remote/recompact.py",
      import.meta.url
    )
  );
  const clean = candidate(profile, "clean");
  const pending = resetCapture();
  const helper = spawn(
    "python",
    [
      "-I",
      "-B",
      "-c",
      readFileSync(source, "utf8") +
        "\nimport sys\nsys.stdout.buffer.write(codex_checkpoint(sys.stdin.buffer,sys.argv[1],sys.argv[2],8192))",
      profile,
      process.env.MF_P54_CLI,
    ],
    {
      env: { ...environment, CODEX_HOME: profile },
      cwd: profile,
      windowsHide: true,
      stdio: ["pipe", "pipe", "inherit"],
    }
  );
  const done = once(helper, "close");
  const output = [];
  helper.stdout.on("data", (chunk) => output.push(chunk));
  const rows = clean.split("\n");
  const checkpoint = rows.findIndex((line) => line.includes(base));
  assert(checkpoint > 0);
  const suffixRows = rows.slice(checkpoint).join("\n");
  const padded = (label) =>
    JSON.stringify(raw("response_item", user(label + "x".repeat(15000)))) + "\n";
  const first = suffixRows + padded("FIRST_BATCH");
  assert(Buffer.byteLength(first) < 3 * 8192);
  helper.stdin.end(first + padded("SECOND_BATCH"));
  const generated = await Promise.race([
    pending,
    done.then(() => {
      throw new Error("Helper stopped before requesting compaction");
    }),
  ]);
  const input = JSON.stringify(generated.body.input);
  assert(input.includes(base) && input.includes("MF_USER_65"));
  assert(
    ![marker, paraphrase, "MF_DROP_TOOL", "MF_USER_54"].some((token) =>
      input.includes(token)
    )
  );
  assert(input.includes("FIRST_BATCH") && !input.includes("SECOND_BATCH"));
  const next = resetCapture();
  replyWithSummary(generated.res);
  const continued = await Promise.race([
    next,
    done.then(() => {
      throw new Error("Helper stopped before continuing the replay");
    }),
  ]);
  const continuation = JSON.stringify(continued.body.input);
  assert(continuation.includes(rebuilt) && continuation.includes("SECOND_BATCH"));
  for (const excluded of [marker, paraphrase, base, "FIRST_BATCH", "MF_DROP_TOOL"]) {
    assert(!continuation.includes(excluded));
  }
  replyWithSummary(continued.res);
  assert.equal((await done)[0], 0);
  const suffix = Buffer.concat(output).toString();
  assert(suffix.includes(rebuilt) && !suffix.includes("mf-replay-"));
  const verified = await open(join(root, "helper-reload"), clean + suffix);
  checkTurns(verified.thread, false);
  const replay = await request(verified.call, resetCapture, false);
  const actual = JSON.stringify(replay.body.input);
  assert(
    actual.includes(rebuilt) &&
      !actual.includes(marker) &&
      !actual.includes(paraphrase)
  );
  replyWithSummary(replay.res);
  await finish(verified.call);
  console.log(
    "Production compaction helper: two clean passes, sanitized checkpoint, fresh process replay OK"
  );

  // A suffix cut preserves the existing native checkpoint in the same
  // rollout. Verify the next request at the isolated loopback sink.
  const nativeHome = join(root, "native-tail");
  const nativePrefix = fixture(nativeHome, false)
    .filter(({ n }) => n < 58)
    .map(({ row }) => row.type === "compacted"
      ? raw("compacted", {
          message: "",
          replacement_history: [
            { type: "compaction", encrypted_content: "MF_NATIVE_SAFE" },
          ],
        })
      : row);
  const restored = await open(nativeHome, nativePrefix.map((r) => JSON.stringify(r)).join("\n") + "\n");
  const nativeReplay = await request(restored.call, resetCapture, false);
  const nativeInput = JSON.stringify(nativeReplay.body.input);
  nativeReplay.res.writeHead(400, { "content-type": "application/json" })
    .end(JSON.stringify({ error: { message: "Synthetic stop" } }));
  assert(nativeInput.includes("MF_NATIVE_SAFE") && nativeInput.includes("MF_USER_57"));
  assert(nativeInput.includes("MF_REPLY_57") && !nativeInput.includes("MF_USER_55"));
  assert(!nativeInput.includes(marker) && !nativeInput.includes(old) && !nativeInput.includes(last));
  await finish(restored.call);
  console.log("Native tail: prior opaque checkpoint and intervening messages replayed OK");

  for (const scenario of Object.keys(cases)) {
    const home = join(root, scenario);
    let bytes = candidate(home, scenario);
    const sameHome = scenario === "same-home";
    if (sameHome) {
      const previous = await open(home, candidate(home, "blank-original"));
      checkTurns(previous.thread, true);
      await finish(previous.call);
      const files = readdirSync(home);
      assert(files.some((name) => stateDatabase.test(name)));
      console.log(
        "Synthetic thread history database present:",
        files.some((name) => historyDatabase.test(name))
      );
    }
    let { call, file, thread } = await open(home, bytes, sameHome);
    const original = intact(scenario);
    const count = checkTurns(thread, original);
    if (!original) {
      assert(!bytes.includes("MF_DROP_TOOL"));
      for (const n of selected) {
        assert(!bytes.includes(`MF_REPLY_${n}`));
      }
    }
    const stale = [
      "blank-original",
      "original",
      "keep-both",
      "message-only",
      "legacy",
      "recompact-stale",
    ].includes(scenario);
    const quoted = ["remove-latest", "later-quote"].includes(scenario);
    if (scenario.startsWith("recompact-")) {
      const after = await recompact(call, resetCapture, file, stale);
      await finish(call);
      // New process, new SQLite files. Only the synthetic rollout survives.
      bytes = after;
      ({ call } = await open(join(root, `${scenario}-replay`), bytes));
    }
    const { body, res } = await request(call, resetCapture, false);
    report(body, res, bytes, scenario, count, stale, quoted);
    await finish(call);
  }
}

if (import.meta.main) {
  assert.equal(process.argv.length, 2);
  const tmp = realpathSync(tmpdir());
  const root = join(tmp, `mf-p54-${randomUUID()}`);
  mkdirSync(root);
  try {
    const peer = fileURLToPath(
      new URL("./codex-reload-lab.mjs", import.meta.url)
    );
    const child = spawn(
      process.execPath,
      [peer, target, control, "--compaction-study"],
      {
        cwd: root,
        stdio: ["pipe", "inherit", "inherit"],
        windowsHide: true,
      }
    );
    const [status] = await once(child, "exit");
    assert.equal(status, 0);
  } finally {
    assert.equal(dirname(realpathSync(root)), tmp);
    assert.equal(realpathSync(root), root);
    rmSync(root, { recursive: true, maxRetries: 20, retryDelay: 100 });
  }
}
