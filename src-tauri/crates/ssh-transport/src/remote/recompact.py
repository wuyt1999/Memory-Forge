"""Optional Codex compaction. Only the cleaned replay suffix can enter this process.
Shared by the local isolated Python runner and the SSH transaction.
"""


class ReplayFailure(ValueError):
    """Only fixed codes can cross the worker boundary."""


def standalone_output(p):
    # Some versions store named tool results as independent response items.
    # Never try to infer a pairing from an item id or a neighbouring call.
    return (p.get("type") == "function_call_output" and "call_id" not in p and "id" in p
            and isinstance(p.get("name"), str) and p["name"].strip()
            and len(p["name"].encode()) <= 256 and isinstance(p.get("output"), (str, list)))


def replay_batches(lines, window):
    """Preflight the whole cleaned suffix before any paid operation."""
    import json
    if type(window) is not int or not 4096 <= window <= 256000:
        raise ValueError("Invalid replay window")
    batches, batch, group = [], [], []
    used = size = group_bytes = 0
    legacy, visible = set(), set()
    pending = {}
    base = False
    for line in lines:
        if len(line) > 16 * 1024 * 1024 or not line.endswith(b"\n"):
            raise ValueError("Missing newline")
        row = json.loads(line)
        kind, p = row["type"], row["payload"]
        ty = p.get("type")
        if kind == "event_msg" and ty in ("agent_message", "user_message"):
            if p.get("message"):
                legacy.add(("user" if ty == "user_message" else "assistant", p["message"].rstrip()))
        elif kind not in ("response_item", "compacted"):
            continue
        size += len(line)
        if size > min(16 * 1024**2, 48 * window):
            raise ValueError("Replay limit")
        if kind == "event_msg":
            continue
        if kind == "compacted":
            if base or batch or group or batches or legacy:
                raise ValueError("Unexpected checkpoint")
            if any(isinstance(entry, dict) and entry.get("type") in ("compaction", "context_compaction")
                   for entry in p.get("replacement_history") or []):
                raise ReplayFailure("ReplayOpaque")
            base = True
        elif ty == "message":
            content = p.get("content", [])
            texts = [content] if isinstance(content, str) else [
                part["text"] for part in content if isinstance(part, dict) and isinstance(part.get("text"), str)]
            for text in texts:
                visible.add((p.get("role"), text.rstrip()))
            visible.add((p.get("role"), "".join(texts).rstrip()))
        elif ty in ("function_call", "custom_tool_call"):
            cid = p.get("call_id")
            if not cid or cid in pending:
                raise ValueError("Ambiguous tool invocation")
            pending[cid] = ty + "_output"
        elif ty in ("function_call_output", "custom_tool_call_output") and not standalone_output(p):
            if pending.pop(p.get("call_id"), None) != ty:
                raise ValueError("Missing tool invocation")

        # An overlapping set of calls and results is indivisible. A cut may
        # occur inside a long turn but never inside a record or a tool group.
        group.append(line)
        group_bytes += len(line)
        if pending:
            continue
        # Keep the existing single-request bound. Leave room in later
        # requests for the previous, validated text-only checkpoint.
        if batch and used + group_bytes > (2 if batches else 3) * window:
            batches.append(batch)
            batch, used = [], 0
        if group_bytes > (2 if batches else 3) * window:
            raise ValueError("Indivisible replay group")
        batch.extend(group)
        used += group_bytes
        group, group_bytes = [], 0
    if batch:
        batches.append(batch)
    if pending or not legacy.issubset(visible) or not 1 <= len(batches) <= 24:
        raise ValueError("Unsafe replay")
    return batches


def codex_checkpoint(lines, home, executable, window=96000, guard=None):
    import time
    try:
        batches = replay_batches(lines, window)
    except ReplayFailure:
        raise
    except (ValueError, KeyError, AttributeError, TypeError) as exc:
        raise ReplayFailure("ReplaySegment") from exc
    deadline = time.monotonic() + 600
    carry = None
    for batch in batches:
        if guard:
            guard()
        if carry:
            batch = [carry] + batch
        remaining = deadline - time.monotonic()
        if remaining < 1:
            raise ReplayFailure("ReplayTimeout")
        if sum(map(len, batch)) > 3 * window:
            raise ReplayFailure("ReplaySummary")
        carry = compact_batch(batch, home, executable, min(90, remaining))
        if not carry:
            raise ReplayFailure("ReplaySummary")
    return carry


def compact_batch(history, home, executable, timeout):
    import datetime
    import json
    import os
    from pathlib import Path
    import subprocess
    import time
    import tempfile
    import threading
    import uuid

    phase = "ReplayEnvironment"

    def check(value):
        if not value:
            raise ReplayFailure(phase)

    def dump(row):
        return json.dumps(row, ensure_ascii=False, allow_nan=False, separators=(",", ":")).encode() + b"\n"

    check(Path(executable).is_absolute() and Path(home).is_absolute())
    tid = str(uuid.uuid4())
    now = datetime.datetime.now(datetime.timezone.utc)
    stamp = now.isoformat(timespec="milliseconds").replace("+00:00", "Z")
    import contextlib

    @contextlib.contextmanager
    def private_dir():
        # Windows can briefly retain a directory handle after app-server exits.
        tmp = tempfile.TemporaryDirectory(prefix="mf-replay-")
        try:
            yield tmp.name
        finally:
            for _ in range(30):
                try:
                    tmp.cleanup()
                    break
                except PermissionError:
                    time.sleep(.1)
            else:
                tmp.cleanup()

    with private_dir() as folder:
        root = Path(folder).resolve()
        path = root / ("rollout-" + now.strftime("%Y-%m-%dT%H-%M-%S-") + tid + ".jsonl")
        meta = dict(id=tid, timestamp=stamp, cwd=str(root), originator="codex_cli_rs",
                    cli_version="0.180.0", source="cli")
        with path.open("xb") as out:
            out.write(dump(dict(type="session_meta", payload=meta, timestamp=stamp)))
            out.writelines(history)
            offset = out.tell()
        env = dict(os.environ, CODEX_HOME=str(home), CODEX_SQLITE_HOME=str(root))
        for key in ("CODEX_THREAD_ID", "CODEX_NOTIFY_WEBHOOK_URL", "CODEX_INTERNAL_ORIGINATOR_OVERRIDE"):
            env.pop(key, None)
        args = [str(executable), "app-server", "--listen", "stdio://", "--log-dir", str(root),
                "-c", "check_for_update_on_startup=false", "-c", "analytics.enabled=false",
                "-c", "notify=[]", "-c", "approval_policy=\"never\"", "-c", "sandbox_mode=\"read-only\""]
        with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                              env=env, cwd=root, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0)) as child:
            expired = threading.Event()

            def stop():
                expired.set()
                child.kill()

            timer = threading.Timer(timeout, stop)
            timer.start()
            try:
                def send(data):
                    child.stdin.write(dump(data))
                    child.stdin.flush()

                def read():
                    raw = child.stdout.readline(8 * 1024 * 1024)
                    check(raw.endswith(b"\n"))
                    obj = json.loads(raw)
                    check("error" not in obj and not ("method" in obj and "id" in obj))
                    return obj

                def call(i, method, params):
                    send(dict(id=i, method=method, params=params))
                    while True:
                        reply = read()
                        if reply.get("id") == i:
                            return reply["result"]

                call(1, "initialize", dict(capabilities=dict(experimentalApi=True), clientInfo=dict(name="memory_forge", version="1.0.0")))
                send(dict(method="initialized", params={}))
                resumed = call(2, "thread/resume", dict(threadId=tid, path=str(path), cwd=str(root),
                                                      excludeTurns=True, sandbox="read-only", approvalPolicy="never"))
                view = resumed["thread"]
                check(view["id"] == tid and Path(view["path"]).samefile(path) and view["status"]["type"] == "idle")
                phase = "ReplayRequest"
                call(3, "thread/compact/start", dict(threadId=tid))
                while True:
                    msg = read()
                    if msg.get("method") == "turn/completed" and msg["params"].get("threadId") == tid:
                        check(msg["params"]["turn"]["status"] == "completed")
                        break
                    check(msg.get("method") != "error")
                call(4, "thread/read", dict(threadId=tid, includeTurns=False))
                phase = "ReplaySummary"
                with path.open("rb") as file:
                    file.seek(offset)
                    appended = file.read(16 * 1024 * 1024 + 1)
                check(len(appended) <= 16 * 1024 * 1024)
                rows = [json.loads(line) for line in appended.splitlines()]
                checkpoints = [r for r in rows if r.get("type") == "compacted"]
                check(len(checkpoints) == 1)
                item = checkpoints[0]
                payload = item["payload"]
                check(isinstance(payload.get("replacement_history"), list) and payload["replacement_history"])
                # Never transplant the host's permissions, paths, tool metadata,
                # encrypted state, or the temporary thread/window identity.
                text = payload.get("message")
                if any(entry.get("type") in ("compaction", "context_compaction")
                       for entry in payload["replacement_history"]):
                    raise ReplayFailure("ReplayNativeResult")
                check(isinstance(text, str) and text.strip() and tid not in text and
                      str(root) not in text and root.as_posix() not in text)
                summary = dict(type="message", role="user", content=[dict(type="input_text", text=text)])
                data = dump(dict(type="compacted", timestamp=stamp, payload=dict(
                    message=text, replacement_history=[summary])))
                check(len(data) <= 8 * 1024 * 1024)
                return data
            except Exception as exc:
                if expired.is_set():
                    raise ReplayFailure("ReplayTimeout") from exc
                if isinstance(exc, ReplayFailure):
                    raise
                raise ReplayFailure(phase) from exc
            finally:
                timer.cancel()
                child.stdin.close()
                try:
                    child.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    child.kill()
