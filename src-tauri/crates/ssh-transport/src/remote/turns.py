"""Whole-turn removal. Never infer boundaries from the visible message order."""


def turn_bound(value, bound, reason):
    if value > bound:
        raise Refused(reason, value)


def visible_prompt(text):
    # Keep this predicate aligned with session-core's user message filter.
    text = text.lstrip()
    if text.startswith(("<environment_context>",
                        "The following is the Codex agent history whose request action you are assessing.",
                        "The following is the Codex agent history added since your last approval assessment.")):
        return False
    heading, _, body = text.partition("\n")
    heading = heading.rstrip()
    if heading == "# AGENTS.md instructions" or heading.startswith("# AGENTS.md instructions for "):
        body = body.lstrip()
        if body.startswith("<INSTRUCTIONS>") and "</INSTRUCTIONS>" in body:
            tail = body.partition("</INSTRUCTIONS>")[2].strip()
            return bool(tail) and not (tail.startswith("<environment_context>")
                                       and tail.endswith("</environment_context>"))
    return True


def checkpoint_kind(p):
    rows = p.get("replacement_history")
    if rows is None:
        text = p.get("message")
        return False if isinstance(text, str) and text.strip() else None
    if not isinstance(rows, list) or not rows:
        return None
    opaque = False
    for row in rows:
        if not isinstance(row, dict) or not isinstance(row.get("type"), str) or not row["type"]:
            return None
        if row["type"] in ("compaction", "context_compaction"):
            data = row.get("encrypted_content")
            if not isinstance(data, str) or not data.strip():
                return None
            opaque = True
    return opaque


def parse_turns(stream, thread, selected=None):
    stream.seek(0)
    turns, ids = [], set()
    current = None
    pos = 0
    barrier = -1
    marks, pending = [], {}
    fault = None
    window, base, replay, replay_start = 96000, -1, 0, 0
    first_kept = False
    latest_opaque = False
    damaged = malformed_at = None
    for i in range(200001):
        line = stream.readline(ROW + 1)
        if not line:
            break
        turn_bound(i + 1, 200000, "TurnRows")
        turn_bound(len(line), ROW, "TurnLine")
        turn_bound(pos + len(line), MAX, "TurnBytes")
        # The ordinary message editor recognizes one truncated reasoning
        # string. Only tolerate it INSIDE a closed turn that is kept intact.
        row = recording_row(line, i + 1, current is not None and damaged is None
                            and not getattr(stream, "compressed", False))
        if row is None:
            damaged, malformed_at = i, pos
            pos += len(line)
            continue
        ordinal = row.get("ordinal")
        require(ordinal is None or type(ordinal) is int and 0 <= ordinal < 2**63, "TurnCoordinates")
        kind, p = row.get("type"), row.get("payload")
        require(isinstance(p, dict) and p.get("thread_id", thread) == thread, "TurnBoundary")
        if not i or kind == "session_meta":
            require(not i and kind == "session_meta" and p.get("id") == thread, "Changed")
        event = p.get("type") if kind == "event_msg" else None
        require(event != "thread_rolled_back", "TurnBoundary")
        marker = kind == "compacted" or event == "context_compacted"
        if event == "token_count" and isinstance(p.get("info"), dict):
            limit = p["info"].get("model_context_window")
            if type(limit) is int and 4096 <= limit <= 10000000:
                window = min(limit, 256000)
        if marker:
            barrier = pos
            if kind == "compacted":
                shape = checkpoint_kind(p)
                latest_opaque = shape is True
                if shape is None:
                    fault = (i, "summary")
                base, replay, replay_start = i, len(line), pos
            elif not (marks and marks[-1]["load"] and marks[-1]["end"] == pos):
                fault = (i, "summary")
            if len(marks) >= 4096:
                raise Refused("TurnBoundary")
            marks.append(dict(start=pos, first=i, ordinal=ordinal, end=pos+len(line), last=i+1, id="",
                              load=len(line) if kind == "compacted" else 0,
                              skipped=damaged is not None))
        elif (kind not in ("session_meta", "turn_context", "response_item", "event_msg",
                           "token_usage_record", "world_state")
              or p.get("type") in ("compaction", "context_compaction", "compaction_trigger")
              or any(p.get(k) is not None for k in ("replacement_history", "retained_context",
                                                     "guardian_history", "resume_metadata"))):
            fault = (i, "summary")
        if event in ("task_started", "turn_started"):
            tid = p.get("turn_id")
            require(current is None and isinstance(tid, str) and 0 < len(tid.encode()) <= 256
                    and tid not in ids, "TurnBoundary")
            ids.add(tid)
            current = dict(id=tid, start=pos, first=i, ordinal=ordinal, prompt="", hashes=set(),
                           load=0, replay=replay, base=base, replay_start=replay_start, opaque=latest_opaque,
                           time=row["timestamp"][:48] if isinstance(row.get("timestamp"), str) else "")
        if current:
            require(p.get("turn_id") in (None, current["id"]), "TurnBoundary")
            if kind == "response_item" or event in ("agent_message", "user_message"):
                current["load"] += len(line)
                replay += len(line)
            if kind == "response_item" and p.get("type") in (
                    "function_call", "custom_tool_call", "function_call_output", "custom_tool_call_output"):
                cid = p.get("call_id")
                # A named output without call_id is a standalone record.
                # Its item id must never consume a pending tool invocation.
                if standalone_output(p):
                    pass
                elif not isinstance(cid, str) or not 0 < len(cid.encode()) <= 256:
                    fault = (i, "tool")
                elif p["type"].endswith("_output"):
                    pair = pending.pop(cid, None)
                    if not pair or pair[0] != current["id"] or pair[1] != p["type"]:
                        fault = (i, "tool")
                else:
                    if cid in pending:
                        fault = (i, "tool")
                    pending[cid] = (current["id"], p["type"] + "_output", i)
            for role, _, part, field in parts(p):
                text = part.get(field)
                if isinstance(text, str) and text.strip():
                    if role == "user" and not visible_prompt(text):
                        continue
                    if role == "user" and not current["prompt"]:
                        current["prompt"] = text
                    if selected is None and len(current["hashes"]) < 128:
                        current["hashes"].add(hashlib.sha256((role + "\n" + text).encode()).hexdigest())
        elif marker and p.get("turn_id") is None:
            pass
        elif event == "item_completed":
            # Late command completion must be contiguous and explicitly owned.
            item = p.get("item")
            require(turns and turns[-1]["last"] == i and p.get("turn_id") == turns[-1]["id"]
                    and isinstance(item, dict) and item.get("type") == "CommandExecution"
                    and isinstance(item.get("id"), str) and item["id"].strip()
                    and item.get("turn_id", turns[-1]["id"]) == turns[-1]["id"], "TurnBoundary")
            turns[-1].update(end=pos + len(line), last=i + 1)
        elif (p.get("turn_id") is not None or kind == "response_item" or
              event in ("user_message", "agent_message")):
            raise Refused("TurnBoundary")
        pos += len(line)
        if event in ("task_complete", "turn_complete", "turn_aborted"):
            require(current is not None and p.get("turn_id") == current["id"], "TurnBoundary")
            current.update(end=pos, last=i + 1)
            turn_bound(len(turns) + 1, 2000, "TurnCount")
            if selected is None:
                current["prompt"] = current["prompt"][:180]
            else:
                # Only retain original and replacement first questions in full.
                keep = not first_kept and len(turns) not in selected
                first_kept |= keep
                if turns and not keep:
                    current["prompt"] = ""
            turns.append(current)
            current = None
    require(current is None, "Active")
    require(0 < len(turns) <= 2000, "TurnBoundary")
    for _, _, index in pending.values():
        if not fault or index > fault[0]:
            fault = (index, "tool")
    for m in marks:
        m["rows"] = i
    turns[0]["marks"] = marks
    turns[0]["malformed_at"] = malformed_at
    suffix, summaries, mi = 0, 0, len(marks)
    for t in reversed(turns):
        while mi and marks[mi-1]["start"] >= t["start"]:
            mi -= 1
            summaries += int(bool(marks[mi]["load"]))
        suffix += t["load"]
        t["replay"] += suffix
        t["summaries"], t["window"] = summaries, window
        near_damage = damaged is not None and t["first"] - 3 <= damaged < t["last"] + 3
        t["compacted"] = t["start"] <= barrier
        t["damaged"] = near_damage
        t["missing"] = damaged is not None and t["first"] <= damaged < t["last"]
        # Only a later intact checkpoint can fence off earlier anomalies.
        reason = None
        if t["compacted"]:
            if fault and fault[0] >= t["base"]:
                reason = fault[1]
            if damaged is not None and damaged > t["base"]:
                reason = "damage"
        t["reason"] = "near" if near_damage else reason
        t["blocked"] = t["reason"] is not None
        t["fallback"] = t["compacted"] and not t["blocked"] and t["base"] >= 0
        t["opaque"] = t["compacted"] and (t["opaque"] or latest_opaque)
        t["skipped"] = damaged is not None and damaged < t["first"]
        t["rows"] = i
    return turns, pos


def turn_preview(stream, thread):
    turns, _ = parse_turns(stream, thread)
    turn_bound(sum(len(t["hashes"]) for t in turns), 24000, "TurnHashes")
    return [dict(time=t["time"], prompt=t["prompt"][:180], count=t["last"] - t["first"],
                 blocked=t["blocked"], reason=t["reason"], compacted=t["compacted"], damaged=t["damaged"],
                 load=t["load"], replay=t["replay"], summaries=t["summaries"], window=t["window"],
                 fallback=t["fallback"], opaque=t["opaque"], hashes=sorted(t["hashes"])) for t in turns]


def cut_turns(stream, thread, selected, recompact=False, *, verification=False):
    require(isinstance(selected, list) and 0 < len(selected) <= 64, "TurnBoundary")
    turns, length = parse_turns(stream, thread, selected)
    require(all(type(i) is int and 0 <= i < len(turns) for i in selected)
            and selected == sorted(set(selected)) and len(selected) < len(turns), "TurnBoundary")
    removed = [t for i, t in enumerate(turns) if i in selected]
    require(not any(t["blocked"] for t in removed), "TurnBoundary")
    kept = next(t for i, t in enumerate(turns) if i not in selected)
    if not verification:
        first = removed[0]
        size = first["replay"] - sum(t["load"] for t in removed)
        # Strict ordering and bounds above prove the entire suffix was selected.
        tail = first["fallback"] and selected[0] + len(selected) == len(turns)
        compact = first["compacted"] and not tail and size * 100 > first["window"] * 65
        require(not (compact and first["opaque"]), "ReplayOpaque")
        require((tail or not first["compacted"] or 0 <= size <= min(16 * 1024**2, 48 * first["window"])) and
                type(recompact) is bool and recompact == compact, "ReplayLimit")
    removed[0]["remaining"] = [t["id"] for i,t in enumerate(turns) if i not in selected]
    earliest = removed[0]["start"]
    extra = [m for m in turns[0]["marks"] if m["start"] >= earliest
             and not any(t["start"] <= m["start"] < t["end"] for t in removed)]
    return length, sorted(removed + extra, key=lambda r: r["start"]), turns[0]["prompt"], kept["prompt"], turns


def shift_ordinal(line, delta):
    # Keep the original UTF-8, CRLF, and byte coordinates, even when the
    # decimal token loses a digit. Never change nested "ordinal" fields.
    if b'"ordinal"' not in line and b'\\u' not in line:
        return line
    import re
    first = re.match(rb'\s*\{\s*"ordinal"\s*:\s*(\d+)\s*[,}]', line)
    if first:
        start, end = first.span(1)
        old = int(first[1])
        require(old >= delta, "TurnCoordinates")
        return line[:start] + str(old-delta).encode().rjust(end-start) + line[end:]
    # parse_turns already validated the object and uniqueness of keys.
    # Walk top-level fields only, including escaped keys and nested values.
    text = line.decode("utf8")
    decoder = json.JSONDecoder()
    pos = text.index("{") + 1
    while True:
        pos = re.compile(r"\s*").match(text, pos).end()
        if text[pos] == "}":
            return line
        key, pos = decoder.raw_decode(text, pos)
        start = re.compile(r"\s*:\s*").match(text, pos).end()
        old, pos = decoder.raw_decode(text, start)
        if key == "ordinal":
            if old is None:
                return line
            require(type(old) is int and old >= delta, "TurnCoordinates")
            return (text[:start] + str(old-delta).rjust(pos-start) + text[pos:]).encode()
        pos = re.compile(r"\s*").match(text, pos).end()
        if text[pos] == "}":
            return line
        pos += 1


def filtered_digest(stream, cut, write=None, legacy_restore=False):
    """Stream retained rows and batch small writes into bounded Zstd frames."""
    length, removed = cut[:2]
    stream.seek(0)
    pos = delta = 0
    sha = hashlib.sha256()
    buf = bytearray()
    for t in removed + [dict(start=length, end=length, first=0, last=0)]:
        while pos < t["start"]:
            line = stream.readline(ROW+1)
            require(0 < len(line) <= ROW and pos+len(line) <= t["start"], "Changed")
            pos += len(line)
            if delta and not legacy_restore and pos-len(line) != cut[4][0]["malformed_at"]:
                line = shift_ordinal(line, delta)
            sha.update(line)
            if write:
                buf.extend(line)
                if len(buf) >= 1024**2:
                    write(bytes(buf))
                    buf.clear()
        while pos < t["end"]:
            data = stream.read(min(1024**2, t["end"]-pos))
            require(data, "Changed")
            pos += len(data)
        delta += t["last"] - t["first"]
    if buf:
        write(bytes(buf))
    require(not stream.read(1), "Changed")
    return sha.hexdigest()


def stage_turns(req, src, out, codec):
    require(req["op"] == "edit" and req.get("clear") is True and req.get("digest")
            and not req.get("release"), "Denied")
    before = codec.stream(src) if codec else src
    cut = cut_turns(before, req["thread"], req["turns"], req.get("recompact", False))

    if req.get("recompact") and "home" in req:
        preflight_history(database_files(req["home"] or os.path.expanduser("~") + "/.codex"), req["thread"], cut)

    def emit(data):
        out.write(codec.frame(data) if codec else data)
        turn_bound(out.tell(), MAX, "TurnBytes")

    expected = filtered_digest(before, cut, emit)
    after = codec.stream(out) if codec else out
    require(digest(after) == expected, "InvalidRecording")
    if req.get("recompact") is True:
        from pathlib import Path
        import shutil
        try:
            # Use only the current user's normal Codex profile on this host.
            home = Path.home() / ".codex"
            require((not req.get("home") or req["home"] == str(home)) and home.resolve() == home, "ReplayEnvironment")
            cli = Path(shutil.which("codex", path=os.pathsep.join(
                ("/usr/local/bin", "/usr/bin", str(Path.home() / ".local/bin")))) or "").resolve()
            require(cli.is_file() and cli.stat().st_uid in (0, os.getuid()) and not cli.stat().st_mode & 0o022, "ReplayEnvironment")
            after.seek(0)
            skip = cut[1][0]["replay_start"]
            while skip:
                chunk = after.read(min(skip, 1024 * 1024))
                require(chunk)
                skip -= len(chunk)
            appendix = codex_checkpoint(iter(lambda: after.readline(ROW + 1), b""), home, cli,
                                        cut[1][0]["window"], check_connection if req.get("progress") else None)
            out.seek(0, os.SEEK_END)
            emit(appendix)
            out.flush()
            after = codec.stream(out) if codec else out
            req["_checkpoint"] = hashlib.sha256(appendix).hexdigest()
            verify_prefix(after, cut, expected, req["_checkpoint"])
        except ReplayFailure as exc:
            raise Refused(str(exc)) from exc
        except Refused as exc:
            if str(exc) == "ReplayEnvironment":
                raise
            raise Refused("RecompactFailed") from exc
        except Exception as exc:
            raise Refused("RecompactFailed") from exc
    kept, _ = parse_turns(after, req["thread"], [])
    require([t["id"] for t in kept] == cut[1][0]["remaining"], "TurnBoundary")
    # digest() operates on the decoded stream. Keep the raw handle positioned at EOF.
    out.seek(0, os.SEEK_END)
    return False, before, after


def verify_prefix(shortened, cut, expected, checkpoint):
    shortened.seek(0)
    length, removed = cut[:2]
    remaining = length - sum(t["end"] - t["start"] for t in removed)
    sha = hashlib.sha256()
    while remaining:
        chunk = shortened.read(min(remaining, 1024 * 1024))
        require(chunk, "ProjectionConflict")
        sha.update(chunk)
        remaining -= len(chunk)
    suffix = shortened.read(8 * 1024 * 1024 + 1)
    require(sha.hexdigest() == expected and len(suffix) <= 8 * 1024 * 1024 and
            not shortened.read(1) and (hashlib.sha256(suffix).hexdigest() if suffix else None)
            == checkpoint, "ProjectionConflict")


def verify_turn_change(tid, src, dst, selected, prior, checkpoint=None):
    inverse = prior is not None and not prior["inverse"]
    original, shortened = (dst, src) if inverse else (src, dst)
    cut = cut_turns(original, tid, selected, verification=True)
    legacy = inverse and not prior.get("numbered")
    verify_prefix(shortened, cut, filtered_digest(original, cut, legacy_restore=legacy), checkpoint)
    return cut, inverse


TURN_TABLES = ("thread_turns", "thread_items", "thread_history_projection_state")
HISTORY_LIMIT = 48 * 1024 * 1024  # Reserve space in the 64 MiB receipt.


def check_history_schema(c, tid):
    triggers = c.execute("SELECT tbl_name,sql FROM hist.sqlite_master WHERE type='trigger'").fetchmany(2)
    if not triggers:
        return
    # Never delete the projection row, even with the known cleanup trigger.
    table, sql = triggers[0]
    require(len(triggers) == 1 and table == TURN_TABLES[2] and re.fullmatch(
        r"create trigger [a-z0-9_]+ after delete on thread_history_projection_state "
        r"(?:for each row )?begin delete from thread_realtime_items where thread_id *= *old\.thread_id *; *end;?",
        " ".join(sql.lower().split())), "TurnSchema")
    require(not c.execute("SELECT 1 FROM hist.thread_realtime_items WHERE thread_id=? LIMIT 1",
                          (tid,)).fetchone(), "TurnRealtime")


def turn_snapshot(c, tid):
    data = []
    budget = HISTORY_LIMIT
    check_history_schema(c, tid)
    for name in TURN_TABLES:
        cur = c.execute(f"SELECT * FROM hist.{name} WHERE thread_id=?", (tid,))
        cols = [col[0] for col in cur.description]
        rows = []
        for row in cur:
            require(len(rows) < 200000 and all(x is None or type(x) in (int, str, float) for x in row),
                    "ProjectionConflict")
            budget -= len(json.dumps(row, ensure_ascii=False).encode())
            turn_bound(HISTORY_LIMIT - budget, HISTORY_LIMIT, "TurnHistory")
            rows.append(list(row))
        data.append([cols, sorted(rows, key=repr)])
        budget -= len(json.dumps(cols, ensure_ascii=False).encode()) + 10 + 2 * len(rows)
        turn_bound(HISTORY_LIMIT - budget, HISTORY_LIMIT, "TurnHistory")
    return data


def history_coordinates(snapshot, removed, length, turns):
    """Map file rows to SQLite ordinals without renumbering historical holes."""
    from bisect import bisect_right
    error = "TurnCoordinates"
    cols, states = snapshot[2]
    skipped = any(t["skipped"] for t in removed)
    require(len(states) <= 1, error)
    if not states or "next_rollout_ordinal" not in cols:
        require(not skipped, error)
        return removed, 0  # Older byte-only schema.
    cursor = dict(zip(cols, states[0]))
    total = cursor.get("next_rollout_ordinal")
    size = cursor.get("next_rollout_byte_offset")
    count = turns[0]["rows"]
    # A generated final summary may not have been indexed yet.
    tail = turns[0]["marks"][-1:]
    if tail and tail[0]["load"] and tail[0]["end"] == length and size == tail[0]["start"]:
        count -= 1
    else:
        require(size == length, error)
    require(type(total) is int and 0 <= total <= 2**63-1-200000, error)
    cols, rows = snapshot[0]
    anchors = {}
    for row in rows:
        item = dict(zip(cols, row))
        key = item.get("turn_id")
        require(key not in anchors, error)
        anchors[key] = item
    # Partial legacy indices can only prove the old uniform mapping.
    if len(anchors) != len(turns) or "rollout_ordinal" not in cols:
        shift = count - total
        require(shift == 0 or (shift == 1 and any(t["skipped"] for t in turns)), error)
        if "rollout_ordinal" in cols:
            require(set(anchors).issubset(t["id"] for t in turns)
                    and all(not t["id"] or t["id"] in anchors for t in removed), error)
            for t in turns:
                item = anchors.get(t["id"])
                if item:
                    require(t["ordinal"] in (None,item["rollout_ordinal"])
                            and item["rollout_ordinal"] == t["first"] - shift * t["skipped"]
                            and item.get("rollout_byte_offset") == t["start"], error)
        return [dict(t, first=t["first"]-shift, last=t["last"]-shift)
                if t["skipped"] else t for t in removed], 0

    positions, gaps, bounds = [], [], {}
    for t in turns:
        item = anchors.get(t["id"])
        require(item is not None and item.get("rollout_byte_offset") == t["start"], error)
        seq = item["rollout_ordinal"]
        require(type(seq) is int and 0 <= seq < total and t["ordinal"] in (None,seq), error)
        # The one known malformed row can be omitted from the logical count.
        gap = seq - t["first"] + int(t["skipped"])
        require(gap >= (gaps[-1] if gaps else 0), error)
        positions.append(t["first"])
        gaps.append(gap)
        bounds[t["id"]] = (seq, seq+t["last"]-t["first"])
    final = total - count + int(turns[-1]["skipped"] or turns[-1]["missing"])
    require(final == gaps[-1] or (turns[-1]["missing"] and final == gaps[-1]+1), error)
    for t in turns:
        if t["missing"]:
            lo, hi = bounds[t["id"]]
            index = bisect_right(positions, t["first"])
            if (gaps[index] if index < len(gaps) else final) == gaps[index-1]:
                bounds[t["id"]] = (lo, hi-1)
    for row in snapshot[1][1]:
        item = dict(zip(snapshot[1][0], row))
        n = item.get("rollout_ordinal")
        if n is not None:
            lo, hi = bounds.get(item.get("turn_id"), (0,0))
            require(type(n) is int and lo <= n < hi, error)

    mapped = []
    for t in removed:
        index = bisect_right(positions, t["first"])-1
        require(index >= 0, error)
        gap = gaps[index]
        if t["first"] >= turns[index]["last"]:
            # A marker between anchors is ambiguous if the gap changes here.
            require(gap == (gaps[index+1] if index+1 < len(gaps) else final), error)
        delta = gap - int(t["skipped"])
        mapped.append(dict(t, first=t["first"]+delta, last=t["last"]+delta))
    # If the entire suffix past a gap disappears, the next cursor must
    # follow the last surviving segment. Never close an internal gap.
    deleted = {t["id"] for t in removed}
    last = next(i for i in reversed(range(len(turns))) if turns[i]["id"] not in deleted)
    trailing = gaps[-1] - gaps[last]
    require(not trailing or not turns[last]["missing"], error)
    return mapped, trailing


def shifted_history(snapshot, removed, length, turns, legacy_restore=False):
    removed, trailing = history_coordinates(snapshot, removed, length, turns)
    deleted = {t["id"]: t for t in removed if t["id"]}
    anchors = {t["id"] for t in removed if t["skipped"] and t["id"]}
    markers = {t["first"] for t in removed if not t["id"]}
    result = []
    for table, (columns, rows) in zip(TURN_TABLES, snapshot):
        keep = []
        for row in rows:
            item = dict(zip(columns, row))
            if table != TURN_TABLES[2]:
                require(isinstance(item.get("turn_id"), str), "ProjectionConflict")
                if item.get("rollout_ordinal") in markers:
                    require(table == TURN_TABLES[1] and item.get("item_type") in (
                        "contextCompaction", "context_compaction", "contextCompacted", "compacted", "compaction"),
                        "TurnCoordinates")
                    continue
                if item["turn_id"] in deleted:
                    t = deleted[item["turn_id"]]
                    if table == TURN_TABLES[0]:
                        if "rollout_byte_offset" in item:
                            require(item["rollout_byte_offset"] == t["start"], "TurnCoordinates")
                        if "rollout_ordinal" in item:
                            require(item["rollout_ordinal"] == t["first"], "TurnCoordinates")
                    if t["skipped"] and table == TURN_TABLES[0]:
                        require(t["id"] in anchors and "rollout_ordinal" in item
                                and "rollout_byte_offset" in item, "TurnCoordinates")
                        anchors.remove(t["id"])
                    for col in ("rollout_byte_offset", "rollout_end_byte_offset", "rollout_ordinal",
                                "rollout_end_ordinal", "updated_at_ordinal"):
                        value = item.get(col)
                        if value is not None:
                            lo, hi = ((t["first"], t["last"] - 1) if "ordinal" in col
                                      else (t["start"], t["end"]))
                            require(type(value) is int and lo <= value <= hi, "TurnCoordinates")
                    continue
            for col in ("rollout_byte_offset", "rollout_end_byte_offset",
                        "next_rollout_byte_offset", "items_revision_byte_offset", "rollout_ordinal",
                        "rollout_end_ordinal", "updated_at_ordinal", "next_rollout_ordinal"):
                if legacy_restore and col in ("items_revision_byte_offset", "rollout_end_ordinal", "updated_at_ordinal"):
                    continue
                value = item.get(col)
                if value is None:
                    continue
                start, end = ("first", "last") if "ordinal" in col else ("start", "end")
                require(type(value) is int and 0 <= value and ("ordinal" in col or value <= length), "ProjectionConflict")
                for t in removed:
                    require(not t[start] < value < t[end] and not
                            (start=="first" and table!=TURN_TABLES[2] and value==t[start]), "TurnCoordinates")
                    if value >= t[end]:
                        item[col] -= t[end] - t[start]
                if col == "next_rollout_ordinal":
                    item[col] -= trailing
            keep.append([item[k] for k in columns])
        result.append([columns, sorted(keep, key=repr)])
    require(not anchors, "TurnCoordinates")
    if not legacy_restore and result[2][1]:
        cursor = dict(zip(result[2][0], result[2][1][0]))
        limit = cursor.get("next_rollout_ordinal")
        revision_end = cursor.get("items_revision_byte_offset")
        if revision_end is not None:
            require(revision_end <= cursor.get("next_rollout_byte_offset", length), "TurnCoordinates")
        for cols, rows in result[:2]:
            for row in rows:
                item = dict(zip(cols, row))
                start = item.get("rollout_ordinal")
                for key in ("rollout_ordinal", "rollout_end_ordinal", "updated_at_ordinal"):
                    n = item.get(key)
                    if n is not None:
                        require((start is None or start <= n) and (limit is None or n < limit), "TurnCoordinates")
    return result


def set_history(c, tid, data):
    # Fixed tables and bound values only. No identifiers from a receipt.
    for name in reversed(TURN_TABLES[:2]):
        c.execute(f"DELETE FROM hist.{name} WHERE thread_id=?", (tid,))
    for name, (columns, rows) in zip(TURN_TABLES[:2], data):
        require(all(r[columns.index("thread_id")] == tid for r in rows), "ProjectionConflict")
        c.executemany(f"INSERT INTO hist.{name} VALUES ({','.join('?' for _ in columns)})", rows)
    columns, rows = data[2]
    require(len(rows) <= 1, "TurnCoordinates")
    if rows:
        fields = dict(zip(columns, rows[0]))
        for field in ("next_rollout_byte_offset", "next_rollout_ordinal", "items_revision_byte_offset", "items_revision"):
            if field in fields:
                c.execute(f"UPDATE hist.thread_history_projection_state SET {field}=? WHERE thread_id=?",
                          (fields[field], tid))
    require(turn_snapshot(c, tid) == data, "ProjectionConflict")


def turn_projection(c, files, path, tid, selected, prior, saved, verified):
    (length, removed, old, new, turns), inverse = verified
    saved.update(turns=selected, inverse=inverse, numbered=True)
    if "hist" in files:
        actual = turn_snapshot(c, tid)
        original_db = prior["original"] if prior else actual
        require([x[0] for x in original_db] == [x[0] for x in actual], "ProjectionConflict")
        projected = shifted_history(original_db, removed, length, turns, inverse and not prior.get("numbered"))
        cols, rows = projected[2]
        if rows and "items_revision" in cols:
            idx = cols.index("items_revision")
            if rows[0][idx] is not None:
                token = prior.get("revision") if prior else c.execute("SELECT hex(randomblob(16))").fetchone()[0]
                if token is not None:
                    require(isinstance(rows[0][idx], str) and isinstance(token, str), "ProjectionConflict")
                    rows[0][idx] = saved["revision"] = token
        require(actual == (projected if inverse else original_db), "ProjectionConflict")
        saved["original"] = original_db
        set_history(c, tid, original_db if inverse else projected)
    if "summary" in files and 0 in selected:
        if inverse:
            old, new = new, old
        update_summary(c, tid, path, ("user", old, new), saved, prior,
                       sync_title=turn_title_auto(path,tid), known_first=True)


def turn_title_auto(path, tid):
    # Fail closed on an unsupported index. Never change an explicit name,
    # even if its text happens to equal the first user prompt.
    try:
        home = path.rsplit("/sessions/", 1)[0]
        folder, _ = parent(home, home, database=True)
        try:
            try:
                fd = os.open("session_index.jsonl", READ, dir_fd=folder)
            except FileNotFoundError:
                return True
        finally:
            os.close(folder)
        with os.fdopen(fd, "rb") as index:
            return title_from_index(index, regular(fd).st_size, tid)
    except (OSError, ValueError, AttributeError, RecursionError, Refused):
        return False


def title_from_index(index, size, tid):
    # Append-only index. A later empty name resets an earlier explicit one.
    limit = 8 * 1024 * 1024
    start = max(0, size - limit - 1)
    index.seek(start)
    data = index.read(limit + 2)
    if len(data) != size - start:
        return False
    if not start and data.startswith(b"\xef\xbb\xbf"):
        data = data[3:]
    lines = data.split(b"\n")
    if size > limit:
        del lines[:1]
    for line in reversed(lines):
        if not line.strip():
            continue
        row = json.loads(line.decode("utf8"), object_pairs_hook=unique)
        if not (isinstance(row, dict) and isinstance(row.get("id"), str)
                and isinstance(row.get("thread_name"), str)):
            return False
        if row["id"] == tid:
            return not row["thread_name"].strip()
    return size <= limit


def preflight_history(files, tid, cut):
    """Release the read transaction before archiving or contacting a model."""
    if "hist" not in files:
        return
    import sqlite3
    from pathlib import Path
    try:
        with contextlib.closing(sqlite3.connect(":memory:", uri=True, timeout=1, isolation_level=None)) as c:
            c.execute("PRAGMA trusted_schema=OFF")
            c.execute("PRAGMA query_only=ON")
            c.execute("ATTACH DATABASE ? AS hist", (Path(files["hist"]).as_uri()+"?mode=ro",))
            c.execute("BEGIN")
            data = turn_snapshot(c, tid)
        shifted_history(data, cut[1], cut[0], cut[4])
    except sqlite3.Error as exc:
        raise Refused("ProjectionConflict") from exc
