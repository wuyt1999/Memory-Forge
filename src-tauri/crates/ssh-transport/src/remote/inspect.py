"""One Linux Codex transaction. Input and output are bounded JSON on stdio."""
import fcntl
import hashlib
import json
import os
import signal
import secrets
import stat
import sys
import time

DIR = os.O_DIRECTORY | os.O_NOFOLLOW | os.O_RDONLY
READ = os.O_NOFOLLOW | os.O_RDONLY | os.O_NONBLOCK
MAX = 1024 * 1024 * 1024
ROW = 16 * 1024 * 1024


class Refused(Exception):
    pass


def require(ok, reason="Denied"):
    if not ok:
        raise Refused(reason)


def private_tree(nodes, uid, gid):
    # Only the verified sessions root can shield inherited group-write bits.
    return (bool(nodes) and stat.S_IMODE(nodes[0].st_mode) == 0o700
            and all(n.st_uid == uid and n.st_gid == gid and
                    not n.st_mode & 0o7002 for n in nodes))


def parent(path, root, database=False):
    require(path.startswith("/"), "SessionPath")
    fd = os.open("/", DIR)
    nodes = []
    boundary = len(root[1:].split("/"))
    for depth, name in enumerate(path[1:].split("/"), 1):
        require(name not in ("", ".", ".."))
        child = os.open(name, os.O_PATH | os.O_NOFOLLOW | os.O_DIRECTORY, dir_fd=fd)
        os.close(fd)
        fd = child
        if depth >= boundary:
            nodes.append(os.fstat(fd))
    info = os.fstat(fd)
    private = private_tree(nodes, os.getuid(), os.getgid())
    require(info.st_uid == os.getuid(), "SessionOwner")
    folder = os.open(".", DIR, dir_fd=fd)
    os.close(fd)
    if not private and info.st_mode & 0o022:
        if not database or not private_database_home(folder, path, info):
            os.close(folder)
            raise Refused("DirectoryMode")
    return folder, private


def regular(fd, private=False):
    st = os.fstat(fd)
    require(stat.S_ISREG(st.st_mode) and st.st_nlink == 1, "FileLinks")
    require(st.st_uid == os.getuid(), "SessionOwner")
    allowed_group = private and st.st_gid == os.getgid()
    require(not st.st_mode & (0o7002 if allowed_group else 0o7022), "FileMode")
    require(0 < st.st_size <= MAX, "Limit")
    return st


def revision(st):
    return (st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns)


def digest(file, copy=None):
    file.seek(0)
    sha = hashlib.sha256()
    total = 0
    while True:
        data = file.read(256 * 1024)
        if not data:
            return sha.hexdigest()
        total += len(data)
        require(total <= MAX, "Limit")
        sha.update(data)
        if copy:
            copy.write(data)


def parts(payload):
    kind = payload.get("type")
    if kind == "item_completed":
        item = payload.get("item") or {}
        role = {"UserMessage": "user", "AgentMessage": "assistant"}.get(item.get("type"))
        if role:
            if isinstance(item.get("text"), str):
                yield role, "completed", item, "text"
            for _, _, part, field in parts(dict(item, type="message", role=role)):
                yield role, "completed", part, field
    elif kind in ("user_message", "agent_message"):
        yield ("user" if kind == "user_message" else "assistant", "event", payload, "message")
    elif kind == "message" and payload.get("role") in ("user", "assistant"):
        role = payload["role"]
        content = payload.get("content")
        if isinstance(content, str):
            yield (role, "response", payload, "content")
        elif isinstance(content, list):
            for item in content:
                if isinstance(item, dict) and item.get("type", "text") in ("input_text", "output_text", "text", "Text"):
                    yield (role, "response", item, "text")


def unique(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), "InvalidRecording")
    return obj


class InvalidRow(Refused):
    def __init__(self, number):
        super().__init__("InvalidRecording")
        self.number = number


def truncated_reasoning(error):
    # Inspect only the complete prefix before the unfinished string. Never
    # serialize this classification probe or use a substring as a type tag.
    if error.msg != "Unterminated string starting at":
        return False
    prefix = error.doc[:error.pos]
    for suffix in ('null}}', 'null}]}}'):
        try:
            row = json.loads(prefix + suffix, object_pairs_hook=unique)
        except json.JSONDecodeError:
            continue
        if isinstance(row, dict) and row.get("type") == "response_item":
            payload = row.get("payload")
            return isinstance(payload, dict) and payload.get("type") == "reasoning"
    return False


def recording_row(line, number, allow_truncated):
    try:
        try:
            row = json.loads(line.rstrip(b"\r\n").decode("utf-8"), object_pairs_hook=unique)
        except json.JSONDecodeError as error:
            if allow_truncated and line.endswith(b"\n") and truncated_reasoning(error):
                return None
            raise
        if isinstance(row, dict):
            return row
    except (ValueError, Refused, RecursionError):
        pass
    raise InvalidRow(number)


def track_activity(active, payload):
    kind = payload.get("type")
    if kind in ("task_started", "turn_started"):
        return (payload.get("turn_id"),)
    if kind in ("task_complete", "turn_complete", "turn_aborted"):
        if active and active[0] is not None:
            require(payload.get("turn_id") in (None, active[0]), "Active")
        return None
    return active


def rewrite(src, dst, req):
    extra = req.get("additional", [])
    if extra:
        require(req.get("clear") is True and req.get("digest") and not req["text"]
                and len(extra) < 64, "Denied")
    targets = [(req["role"], req["old"])] + [(r, s) for r, s in extra]
    require(all(r in ("user", "assistant") and isinstance(s, str) and s for r, s in targets),
            "Denied")
    require(len(set(targets)) == len(targets), "Ambiguous")
    if req.get("role") == "user" and req["text"]:
        require(visible_prompt(req["text"]), "Denied")
    wanted = set(targets)
    seen = {}
    turn = 0
    last_reply = None
    previous_message = None
    active = None
    ordinal = -1
    compacted = False
    found = False
    skipped = None
    last_valid = last_match = -1
    src.seek(0)
    while True:
        line = src.readline(ROW + 1)
        if not line:
            break
        require(len(line) <= ROW and src.tell() <= MAX, "Limit")
        ordinal += 1
        if line.strip():
            row = recording_row(line, ordinal + 1, found and skipped is None)
            if row is None:
                if last_match >= 0 and ordinal - last_match <= 3:
                    raise InvalidRow(ordinal + 1)
                last_reply = None
                skipped = ordinal
                dst.write(line)
                continue
            last_valid = ordinal
            if seen and row.get("type") == "compacted":
                compacted = True
            payload = row.get("payload")
            if isinstance(payload, dict):
                if row.get("type") == "session_meta" or payload.get("type") == "session_meta":
                    require(payload.get("id") == req["thread"], "Changed")
                    found = True
                event = payload.get("type")
                changed = False
                if event in ("task_complete", "turn_complete") and last_reply:
                    old, owner = last_reply
                    if (payload.get("last_agent_message") == old
                            and payload.get("thread_id", req["thread"]) == req["thread"]
                            and (owner is None or payload.get("turn_id", owner) == owner)):
                        payload["last_agent_message"] = req["text"]
                        changed = True
                if event in ("task_started", "task_complete", "turn_started", "turn_complete", "turn_aborted"):
                    active = track_activity(active, payload)
                    turn += 1
                    last_reply = None
                elif row.get("type") in ("turn_context", "session_meta", "compacted") or event in ("turn_context", "context_compacted"):
                    turn += 1
                    last_reply = None
                message = event in ("message", "agent_message", "user_message") or (
                    event == "item_completed" and (payload.get("item") or {}).get("type") in ("AgentMessage", "UserMessage"))
                if message:
                    last_reply = None
                matched = None
                for role, kind, part, field in parts(payload):
                    value = part.get(field)
                    if not isinstance(value, str) or (role, value) not in wanted:
                        continue
                    if skipped is not None and ordinal - skipped <= 3:
                        raise InvalidRow(skipped + 1)
                    last_match = ordinal
                    matched = (role, value)
                    require(matched not in seen or previous_message == matched, "Ambiguous")
                    start, index, kinds, ids = seen.setdefault((role, value), (turn, ordinal, set(), {}))
                    # Never associate nearby copies that explicitly name different turns/items.
                    for key, ident in (("turn", payload.get("turn_id")), ("item", payload.get("item_id")),
                                       ("item", (payload.get("item") or {}).get("id"))):
                        if ident is not None:
                            require(isinstance(ident, str) and ids.setdefault(key, ident) == ident, "Ambiguous")
                    if active and active[0] and "turn" in ids:
                        require(ids["turn"] == active[0], "Ambiguous")
                    if role == "assistant":
                        last_reply = value, ids.get("turn")
                    require(not changed and kind not in kinds and turn == start
                            and ordinal - index <= 3, "Ambiguous")
                    require(payload.get("thread_id", req["thread"]) == req["thread"], "Changed")
                    require(not part.get("text_elements"), "Ambiguous")
                    kinds.add(kind)
                    part[field] = req["text"]
                    changed = True
                if message:
                    previous_message = matched
                if changed:
                    end = b"\r\n" if line.endswith(b"\r\n") else b"\n" if line.endswith(b"\n") else b""
                    line = json.dumps(row, separators=(",", ":"), ensure_ascii=False, allow_nan=False).encode() + end
                    require(len(line) <= ROW, "Limit")
        dst.write(line)
    if skipped is not None and last_valid <= skipped:
        raise InvalidRow(skipped + 1)
    require(found and seen.keys() == wanted, "Changed")
    require(active is None, "Active")
    return compacted


def create(folder, name):
    fd = os.open(name, os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_RDWR, 0o600, dir_fd=folder)
    return os.fdopen(fd, "w+b")


def sync(file):
    file.flush()
    os.fsync(file.fileno())


def backup(folder, name, src, expected):
    try:
        out = create(folder, name)
    except FileExistsError:
        with os.fdopen(os.open(name, READ, dir_fd=folder), "rb") as existing:
            regular(existing.fileno())
            require(digest(existing) == expected, "Changed")
        return
    try:
        with out:
            require(digest(src, out) == expected, "Changed")
            sync(out)
        with os.fdopen(os.open(name, READ, dir_fd=folder), "rb") as saved:
            regular(saved.fileno())
            require(digest(saved) == expected, "Changed")
        os.fsync(folder)
    except BaseException:
        os.unlink(name, dir_fd=folder)
        raise


def verify_before(req, before):
    inline = (req["op"] == "edit" and not req.get("clear")
              and req.get("digest") is None and req["text"].strip())
    if not inline:
        require(before == req.get("digest"), "Changed")


def projection_backup(vault, name):
    try:
        fd = os.open(name, READ, dir_fd=vault)
    except FileNotFoundError:
        return None
    with os.fdopen(fd, "rb") as data:
        require(regular(fd).st_size <= 4 * ROW, "ProjectionConflict")
        return json.load(data, object_pairs_hook=unique)


@contextlib.contextmanager
def coordinated_write(home, req, src, out, vault, token, before, after):
    marker = token + ".pending"
    try:
        os.stat(marker, dir_fd=vault, follow_symlinks=False)
    except FileNotFoundError:
        pass
    else:
        raise Refused("ProjectionPending")
    files = database_files(home)
    previous = None
    if req["op"] == "restore":
        previous = projection_backup(vault, token + "." + before + "." + after + ".sync")
    pending = False
    published = [False]

    def persist(saved):
        nonlocal pending
        filename = token + "." + after + "." + before + ".sync"
        payload = json.dumps(saved, ensure_ascii=False, separators=(",", ":")).encode()
        require(len(payload) <= 4 * ROW, "Limit")
        temp = ".sync-" + secrets.token_hex(16)
        with create(vault, temp) as data:
            data.write(payload)
            sync(data)
        os.replace(temp, filename, src_dir_fd=vault, dst_dir_fd=vault)
        with create(vault, marker) as data:
            pending = True
            data.write((before + " " + after).encode())
            sync(data)
        os.fsync(vault)

    try:
        with projections(files, home + "/sessions/" + req["path"], req["thread"],
                         src, out, previous, persist, req["op"] == "restore", req.get("turns"), req.get("_checkpoint")):
            yield published
    except BaseException as exc:
        if pending and published[0]:
            # WAL databases and rename are not one crash-atomic operation.
            # Keep both proofs and block blind retries after an uncertain commit.
            raise Refused("ProjectionPending") from exc
        if pending:
            os.unlink(marker, dir_fd=vault)
        raise
    if pending:
        os.unlink(marker, dir_fd=vault)
        os.fsync(vault)


def lock_status(src, st):
    # Keep the lease for an actual write. The probe releases it on file close.
    try:
        fcntl.flock(src, fcntl.LOCK_EX | fcntl.LOCK_NB)
        signal.signal(signal.SIGIO, signal.SIG_IGN)
        fcntl.fcntl(src, fcntl.F_SETLEASE, fcntl.F_RDLCK)
    except BlockingIOError:
        return {"status": "occupied"}
    age = time.time() - st.st_mtime
    if age < 60:
        return {"status": "recent", "seconds": 60 - max(0, int(age))}
    return {"status": "free"}


def edit_proof(req, st, content_digest):
    # Bind the exact replacement, not just its second-granularity SFTP mtime.
    fields = (req["path"], req["thread"], revision(st), content_digest)
    return hashlib.sha256(json.dumps(fields).encode()).hexdigest()


def write_status(src, st, req):
    status = lock_status(src, st)
    proof = req.get("lastEdit")
    if (status["status"] != "recent" or not proof or req.get("resumed")
            or req["op"] not in ("probe", "edit") or st.st_mtime > time.time()):
        return status, None
    # Recompute under the lock on BOTH probe and submit. Reuse the result
    # only within this invocation, never a digest from the UI or an inspect.
    before = digest(src)
    require(revision(os.fstat(src.fileno())) == revision(st), "Changed")
    if fcntl.fcntl(src, fcntl.F_GETLEASE) != fcntl.F_RDLCK:
        return {"status": "occupied"}, None
    if edit_proof(req, st, before) != proof:
        return status, None
    return {"status": "free"}, before


def report(req, stage):
    if req.get("progress") is True:
        try:
            print("@" + stage, flush=True)
        except OSError:
            # Losing the client must never prevent unarchive or rollback.
            pass


def verify_released(req, home, path, src, st):
    require(revision(st) == req["restored_revision"], "Changed")
    archived = home + "/archived_sessions/" + os.path.basename(path)
    require(not any(os.path.lexists(p) for p in (path + ".zst", archived, archived + ".zst")), "Changed")
    require(release_state(database_files(home), req["thread"], path) == req["original_state"], "Changed")
    require(fcntl.fcntl(src, fcntl.F_GETLEASE) == fcntl.F_RDLCK, "Active")
    check_connection()


def resume_once(resumed):
    require(resumed.get("resumed") and resumed["release"] is False and resumed.get("digest"), "ReleaseStopped")
    try:
        return run(resumed, after_release=True)
    except Refused as error:
        if str(error) == "Active":
            raise Refused("ReleaseStopped") from error
        raise


def run(req, after_release=False):
    require(bool(req.get("resumed")) == after_release, "Denied")
    if not after_release and req["op"] in ("edit", "restore"):
        report(req, "checking")
    os.umask(0o077)
    require(os.getuid() != 0, "SessionRoot")
    path = req["path"]
    require(path.endswith((".jsonl", ".jsonl.zst")) and all(p not in ("", ".", "..") for p in path.split("/")))
    home = req["home"] or os.path.expanduser("~") + "/.codex"
    directory, name = (home + "/sessions/" + path).rsplit("/", 1)
    folder, private = parent(directory, home + "/sessions")
    packed_guard(name, folder, req)
    with os.fdopen(os.open(name, READ, dir_fd=folder), "rb") as src:
        st = regular(src.fileno(), private)
        if path.endswith(".jsonl.zst"):
            if req["op"] == "edit" and "turns" not in req:
                require(st.st_size <= PackedSession.MAX_FILE, "ZstdLimit")
            if req["op"] == "inspect":
                PackedSession()
        require(st.st_size == req["size"] and int(st.st_mtime) == req["mtime"], "Changed")
        require(hashlib.sha256(src.read(req["length"])).hexdigest() == req["prefix"], "Changed")
        token = hashlib.sha256(path.encode()).hexdigest()
        store = ".memory-forge-backups"
        op = req["op"]
        require(op in ("probe", "inspect", "edit", "restore"))
        before = None
        if op != "inspect":
            require(st.st_mode & 0o200, "SessionMetadata")
            status, before = write_status(src, st, req)
            if op == "probe":
                require(revision(os.fstat(src.fileno())) == revision(st), "Changed")
                return status
            if req.get("release") is True:
                require(status["status"] == "occupied", "Changed")
                resumed = release_for_save(req, home, folder, src, st, token)
                src.close()
                return resume_once(resumed)
            if after_release:
                require(status["status"] in ("free", "recent"), "Active")
                before = digest(src)
                verify_before(req, before)
                verify_released(req, home, directory + "/" + name, src, st)
            else:
                require(status["status"] == "free", "Active")
            require(not os.listxattr(src.fileno()) and st.st_gid == os.getgid(), "SessionMetadata")
        if before is None:
            before = digest(src)
        require(revision(regular(src.fileno(), private)) == revision(st), "Changed")
        key = token + "." + before + "."
        if op == "inspect" and req.get("turnPlan") is True:
            stream = PackedSession().stream(src) if path.endswith(".zst") else src
            turns = turn_preview(stream, req["thread"])
            require(revision(os.fstat(src.fileno())) == revision(st) and
                    revision(os.stat(name, dir_fd=folder, follow_symlinks=False)) == revision(st), "Changed")
            return {"digest": before, "backups": [], "turns": turns}
        if op == "inspect":
            try:
                vault = os.open(store, DIR, dir_fd=folder)
            except FileNotFoundError:
                return {"digest": before, "backups": []}
            info = os.fstat(vault)
            require(info.st_uid == os.getuid() and info.st_mode & 0o077 == 0, "BackupMode")
            items = []
            with os.scandir(vault) as entries:
                for entry in entries:
                    if entry.name.startswith(key) and entry.name.endswith(".bak") and entry.is_file(follow_symlinks=False):
                        val = entry.name[len(key):-4]
                        if len(val) == 64 and all(ch in "0123456789abcdef" for ch in val):
                            try:
                                stamp = entry.stat(follow_symlinks=False).st_mtime_ns // 1000000
                            except FileNotFoundError:
                                continue
                            items.append((max(0, stamp), val))
                            if len(items) == 32:
                                break
            items.sort(reverse=True)
            return {"digest": before, "backups": [v for _, v in items],
                    "backupTimes": [t for t, _ in items]}
        # Inline saves validate the displayed revision and old message in this
        # locked transaction. Destructive actions still require an inspected digest.
        verify_before(req, before)
        try:
            os.mkdir(store, 0o700, dir_fd=folder)
        except FileExistsError:
            pass
        vault = os.open(store, DIR, dir_fd=folder)
        info = os.fstat(vault)
        require(info.st_uid == os.getuid() and info.st_mode & 0o077 == 0, "BackupMode")
        reconcile_release(vault, token, req["thread"], directory + "/" + name, home, before)
        temp = ".mf-" + secrets.token_hex(16)
        out = create(folder, temp)
        try:
            with out:
                report(req, "prepare")
                if op == "edit":
                    compacted, left, right = stage_recording(req, src, out)
                else:
                    val = req["backup"]
                    require(len(val) == 64 and all(ch in "0123456789abcdef" for ch in val))
                    with os.fdopen(os.open(key + val + ".bak", READ, dir_fd=vault), "rb") as saved:
                        regular(saved.fileno())
                        compacted, left, right = stage_recording(req, src, out, saved)
                require(out.tell() <= MAX, "Limit")
                os.fchmod(out.fileno(), stat.S_IMODE(st.st_mode))
                sync(out)
                after = digest(out)
                require(before != after, "Changed")
                if not after_release:
                    report(req, "backup")
                backup(vault, token + "." + after + "." + before + ".bak", src, before)
                os.fsync(folder)
                if after_release:
                    verify_released(req, home, directory + "/" + name, src, st)
                report(req, "database")
                with coordinated_write(home, req, left, right, vault, token, before, after) as published:
                    report(req, "write")
                    # Repeat the no-follow walk immediately before replacement.
                    current, still_private = parent(directory, home + "/sessions")
                    try:
                        require(private == still_private and os.path.samestat(os.fstat(current), os.fstat(folder)), "Changed")
                    finally:
                        os.close(current)
                    require(revision(os.stat(name, dir_fd=folder, follow_symlinks=False)) == revision(st), "Changed")
                    require(revision(os.stat(temp, dir_fd=folder, follow_symlinks=False)) == revision(regular(out.fileno(), private)), "Changed")
                    require(fcntl.fcntl(src, fcntl.F_GETLEASE) == fcntl.F_RDLCK, "Active")
                    if req.get("resumed") or req.get("recompact"):
                        check_connection()
                    packed_guard(name, folder, req)
                    os.replace(temp, name, src_dir_fd=folder, dst_dir_fd=folder)
                    published[0] = True
                    temp = None
                    os.fsync(folder)
                    report(req, "verify")
                    with os.fdopen(os.open(name, READ, dir_fd=folder), "rb") as result:
                        final = regular(result.fileno(), private)
                        prefix = hashlib.sha256(result.read(4096)).hexdigest()
                        require(digest(result) == after, "SessionIO")
                        require(revision(os.fstat(result.fileno())) == revision(final), "SessionIO")
                receipt = {"digest": after, "backups": [before],
                           "revision": {"before": before, "size": final.st_size,
                                        "modified": int(final.st_mtime), "prefix": prefix}}
                if compacted is not None:
                    receipt["compacted"] = compacted
                    receipt["revision"]["editProof"] = edit_proof(req, final, after)
                return receipt
        finally:
            if temp:
                os.unlink(temp, dir_fd=folder)


if __name__ == "__main__":
    try:
        print(json.dumps(run(json.loads(sys.stdin.buffer.read(256 * 1024 + 1)))))
    except InvalidRow as error:
        print(json.dumps({"error": "InvalidRecording", "line": error.number}))
    except Refused as error:
        if len(error.args) == 2:
            print(json.dumps({"error": error.args[0], "value": error.args[1]}))
        else:
            print(json.dumps({"error": str(error)}))
    except BlockingIOError:
        print('{"error":"Active"}')
    except PermissionError:
        print('{"error":"SessionAccess"}')
    except (FileNotFoundError, NotADirectoryError):
        print('{"error":"SessionPath"}')
    except (AttributeError, NotImplementedError):
        print('{"error":"SessionUnsupported"}')
    except (ValueError, UnicodeError):
        print('{"error":"InvalidRecording"}')
    except Exception:
        print('{"error":"SessionIO"}')
