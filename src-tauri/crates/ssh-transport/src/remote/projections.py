"""SQLite projection support. Bundled before inspect.py in the fixed SSH program."""
import contextlib
import re


def sole_group(uid, gid, name, group, members, accounts):
    return (uid != 0 and gid != 0 and name == group
            and all(member == name for member in members)
            and [(a.pw_name, a.pw_uid) for a in accounts if a.pw_gid == gid] == [(name, uid)])


def private_database_home(fd, path, info):
    # Restrict the exception to the login user's own ~/.codex. Never extend
    # it to custom roots, database files, sidecars or shared groups.
    import grp
    import pwd
    uid, gid = os.getuid(), os.getgid()
    if info.st_gid != gid or stat.S_IMODE(info.st_mode) != 0o775:
        return False
    try:
        account = pwd.getpwuid(uid)
        if path != os.path.join(account.pw_dir, ".codex") or account.pw_gid != gid:
            return False
        home = os.stat(account.pw_dir, follow_symlinks=False)
        if not stat.S_ISDIR(home.st_mode) or home.st_uid != uid or home.st_mode & 0o022:
            return False
        if "system.posix_acl_access" in os.listxattr(fd):
            return False
        group = grp.getgrgid(gid)
        return sole_group(uid, gid, account.pw_name, group.gr_name, group.gr_mem, pwd.getpwall())
    except (KeyError, OSError):
        return False


def database_files(home):
    # Never select between competing schema versions or create a missing DB.
    root, _ = parent(home, home, database=True)
    try:
        names = os.listdir(root)
        result = {}
        for alias, stem in (("hist", "thread_history"), ("summary", "state")):
            matches = [n for n in names if re.fullmatch(stem + r"_\d+\.sqlite", n)]
            require(len(matches) <= 1, "ProjectionConflict")
            if not matches:
                continue
            name = matches[0]
            for suffix in ("", "-wal", "-shm", "-journal"):
                try:
                    st = os.stat(name + suffix, dir_fd=root, follow_symlinks=False)
                except FileNotFoundError:
                    if suffix:
                        continue
                    raise
                require(stat.S_ISREG(st.st_mode) and st.st_nlink == 1 and
                        st.st_uid == os.getuid() and not st.st_mode & 0o7022, "ProjectionConflict")
            result[alias] = home + "/" + name
        return result
    finally:
        os.close(root)


def changes_between(src, dst, thread):
    # Restore derives the inverse from verified files, never from executable
    # instructions or arbitrary SQL in a backup. Ordinals count physical rows.
    src.seek(0)
    dst.seek(0)
    changes = []
    target = None
    ordinal = 0
    while True:
        a, b = src.readline(ROW + 1), dst.readline(ROW + 1)
        if not a and not b:
            break
        require(a and b and max(len(a), len(b)) <= ROW, "ProjectionConflict")
        if a != b:
            left, right = [json.loads(x, object_pairs_hook=unique) for x in (a, b)]
            payload = left["payload"]
            require(payload.get("thread_id", thread) == thread, "ProjectionConflict")
            old_parts = list(parts(payload))
            new_parts = list(parts(right["payload"]))
            require(len(old_parts) == len(new_parts), "ProjectionConflict")
            changed = False
            for (role, kind, part, field), (_, _, other, key) in zip(old_parts, new_parts):
                old, new = part.get(field), other.get(key)
                if old == new:
                    continue
                require(isinstance(old, str) and isinstance(new, str) and not changed,
                        "ProjectionConflict")
                require(target is None or target == (role, old, new), "ProjectionConflict")
                target = (role, old, new)
                part[field] = new
                item = payload.get("item") or {}
                changes.append((left.get("ordinal", ordinal), src.tell(), len(b) - len(a),
                                kind, item.get("id"), payload.get("turn_id")))
                changed = True
            require(changed and left == right and len(changes) <= 3, "ProjectionConflict")
        ordinal += 1
    require(target and all(type(c[0]) is int and c[0] >= 0 for c in changes), "ProjectionConflict")
    return target, changes


def patch_item(raw, role, old, new):
    item = json.loads(raw, object_pairs_hook=unique)
    matches = []
    if isinstance(item.get("text"), str):
        matches.append((item, "text"))
    for _, _, part, field in parts(dict(item, type="message", role=role)):
        matches.append((part, field))
    selected = [(p, k) for p, k in matches if p.get(k) == old]
    require(len(selected) == 1 and not selected[0][0].get("text_elements"), "ProjectionConflict")
    part, key = selected[0]
    part[key] = new
    return json.dumps(item, ensure_ascii=False, separators=(",", ":"), allow_nan=False)


def legacy_restore(c, tid, dst, target, changes):
    # A P7 edit could touch only response_item. Allow undo only when the
    # neighbouring completed item and the existing projection prove the backup.
    if len(changes) != 1 or changes[0][3] != "response":
        return False
    role, _, new = target
    ordinal = changes[0][0]
    size = dst.tell()
    dst.seek(0)
    for idx, line in enumerate(dst):
        if idx < ordinal - 1:
            continue
        if idx > ordinal + 1:
            break
        if idx == ordinal or not line.strip():
            continue
        payload = json.loads(line, object_pairs_hook=unique).get("payload") or {}
        if not any(r == role and k == "completed" and obj.get(field) == new
                   for r, k, obj, field in parts(payload)):
            continue
        item_id = payload["item"].get("id")
        if not item_id or payload.get("thread_id", tid) != tid:
            continue
        rows = c.execute("SELECT item_json FROM hist.thread_items WHERE thread_id=? "
                         "AND item_id=? AND rollout_ordinal=? AND item_type=? LIMIT 2",
                         (tid, item_id, idx, "userMessage" if role == "user" else "agentMessage")).fetchall()
        if len(rows) != 1:
            continue
        patch_item(rows[0][0], role, new, new)
        cursor = c.execute("SELECT next_rollout_byte_offset FROM hist.thread_history_projection_state "
                           "WHERE thread_id=?", (tid,)).fetchone()
        return cursor == (size,)
    return False


def update_history(c, tid, target, changes, size, saved):
    role, old, new = target
    expected = "userMessage" if role == "user" else "agentMessage"
    completed = [x for x in changes if x[3] == "completed"]
    hits = 0
    for ordinal, _, _, _, item, turn in completed or changes:
        sql = ("SELECT turn_id,item_id,item_type,item_json FROM hist.thread_items "
               "WHERE thread_id=? AND rollout_ordinal=? LIMIT 2")
        rows = c.execute(sql, (tid, ordinal)).fetchall()
        if not rows:
            continue
        require(len(rows) == 1 and not hits, "ProjectionConflict")
        turn_id, item_id, kind, raw = rows[0]
        require(kind == expected and (not item or item_id == item) and
                (not turn or turn_id == turn) and len(raw) <= ROW, "ProjectionConflict")
        changed = patch_item(raw, role, old, new)
        saved["item"] = [turn_id, item_id, raw]
        args = (tid, turn_id, item_id, ordinal)
        where = " WHERE thread_id=? AND turn_id=? AND item_id=? AND rollout_ordinal=?"
        require(c.execute("UPDATE hist.thread_items SET item_json=?" + where +
                          " AND item_json=?", (changed,) + args + (raw,)).rowcount == 1,
                "ProjectionConflict")
        require(c.execute("SELECT item_json FROM hist.thread_items" + where, args).fetchone()
                == (changed,), "ProjectionConflict")
        hits += 1
    cursor = c.execute("SELECT next_rollout_byte_offset FROM hist.thread_history_projection_state "
                       "WHERE thread_id=?", (tid,)).fetchone()
    if not hits:
        require(not cursor and not c.execute("SELECT 1 FROM hist.thread_items WHERE thread_id=? LIMIT 1",
                                             (tid,)).fetchone(), "ProjectionConflict")
    if cursor:
        require(0 <= cursor[0] <= size, "ProjectionConflict")
    # Compare in original byte coordinates even when both mirrors changed.
    saved["offsets"] = [[end, delta] for _, end, delta, *_ in changes if delta]
    for end, delta in reversed(saved["offsets"]):
        for table, col in (("thread_turns", "rollout_byte_offset"),
                           ("thread_turns", "rollout_end_byte_offset"),
                           ("thread_history_projection_state", "next_rollout_byte_offset")):
            c.execute(f"UPDATE hist.{table} SET {col}={col}+? WHERE thread_id=? AND {col}>=?",
                      (delta, tid, end))
    if role != "user" or not hits:
        return False
    first = c.execute("SELECT min(rollout_ordinal) FROM hist.thread_items "
                      "WHERE thread_id=? AND item_type='userMessage'", (tid,)).fetchone()[0]
    return first in [x[0] for x in completed or changes]


def summary_text(text):
    # Some Codex versions omit one final line terminator in derived fields.
    if text.endswith("\r\n"):
        return text[:-2]
    return text[:-1] if text.endswith("\n") else text


def update_summary(c, tid, path, target, saved, allowed):
    role, old, new = target
    fields = ("first_user_message", "preview", "title")
    row = c.execute("SELECT rollout_path,first_user_message,preview,title FROM summary.threads "
                    "WHERE id=?", (tid,)).fetchone()
    if not row:
        return
    require(row[0] == path, "ProjectionConflict")
    if role != "user" or allowed is False:
        return
    candidates = (old, summary_text(old))
    if allowed is None and row[1] and row[1] not in candidates:
        return
    for col, value in zip(fields, row[1:]):
        replacement = new
        if allowed is not None:
            if col not in allowed["fields"]:
                continue
            expected = allowed.get("written", {}).get(col, old)
            replacement = allowed["fields"][col]
            require(value == expected and expected in candidates
                    and replacement in (new, summary_text(new)), "ProjectionConflict")
        elif not row[1] or not value or value not in candidates:
            continue
        elif value != old:
            replacement = summary_text(new)
        saved["fields"][col] = value
        saved.setdefault("written", {})[col] = replacement
        require(c.execute(f"UPDATE summary.threads SET {col}=? WHERE id=? AND {col}=?",
                          (replacement, tid, value)).rowcount == 1, "ProjectionConflict")
        require(c.execute(f"SELECT {col} FROM summary.threads WHERE id=?", (tid,)).fetchone()
                == (replacement,), "ProjectionConflict")


@contextlib.contextmanager
def projections(files, path, tid, src, dst, previous, persist, restoring=False):
    if not files:
        require(previous is None, "ProjectionConflict")
        yield
        return
    try:
        import sqlite3
        from pathlib import Path
    except ImportError:
        raise Refused("SessionUnsupported")
    publishing = False
    try:
        target, changes = changes_between(src, dst, tid)
        saved = {"thread": tid, "databases": sorted(files), "fields": {}}
        if previous is not None:
            require(previous["thread"] == tid and previous["databases"] == sorted(files),
                    "ProjectionConflict")
        with contextlib.closing(sqlite3.connect(":memory:", uri=True, timeout=1,
                                               isolation_level=None)) as c:
            c.execute("PRAGMA trusted_schema=OFF")
            c.execute("PRAGMA temp_store=MEMORY")
            for alias, file in files.items():
                require(alias in ("hist", "summary"), "ProjectionConflict")
                c.execute("ATTACH DATABASE ? AS " + alias, (Path(file).as_uri() + "?mode=rw",))
                c.execute("PRAGMA " + alias + ".synchronous=FULL")
            c.execute("BEGIN IMMEDIATE")
            first = True
            if "hist" in files:
                if restoring and previous is None and legacy_restore(c, tid, dst, target, changes):
                    first = False
                else:
                    first = update_history(c, tid, target, changes, src.tell(), saved)
            if "summary" in files:
                update_summary(c, tid, path, target, saved, previous if first else False)
            persist(saved)
            publishing = True
            yield
            c.commit()
    except (sqlite3.Error, ValueError, TypeError, KeyError, OverflowError) as exc:
        raise Refused("SessionIO" if publishing else "ProjectionConflict") from exc
